//! Partitions: how agents are spread over Raft groups, and the channels that carry messages between
//! groups (L3, L4-D2, L4-D3). No I/O.
//!
//! An agent's partition is the top bits of a fixed hash of its id, so every node places it alike.
//! A message for an agent in another partition is journaled where it was sent, and leaves as
//! [`Mail`] once that commits. The receiver takes each sender's messages in order, so all it keeps
//! of them is how far it has got, and acknowledges them once they commit there. The sender keeps a
//! message until then, and its next leader sends what is unacknowledged again.
//!
//! The receiver decides once whether to take a message, and journals the decision before it
//! acknowledges. One it refuses goes back to the agent that sent it, as a bounce on the channel
//! the other way, which is never refused. So each message becomes exactly one event: where it was
//! sent, or as a bounce where it came from (L4-D2).
//!
//! The receiver's acknowledgements say how much room each tenant has, and the sender holds messages
//! for a tenant's agents while it has sent as much beyond what was acknowledged (L4-D3). A message
//! takes its sequence number only when it goes, so a tenant's held messages hold up no other's, and
//! every replica of the sender, applying the same journal, releases them alike.

use std::collections::{BTreeMap, VecDeque};

use crate::agent::{AgentId, Handle, TenantId, footprint};

/// The agents whose ids hash to `prefix` in their top `depth` bits: one Raft group's share.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Partition {
    pub(crate) depth: u8,
    pub(crate) prefix: u64,
}

impl Partition {
    /// The one partition of depth 0, which holds every agent.
    pub const ALL: Self = Self {
        depth: 0,
        prefix: 0,
    };

    /// The partition that holds `agent` among the `2^depth` of that depth.
    pub fn of(agent: AgentId, depth: u8) -> Self {
        let shift = 64_u32.saturating_sub(depth.into());
        Self {
            depth,
            prefix: hash(agent).checked_shr(shift).unwrap_or(0),
        }
    }

    /// Every partition of depth `depth`.
    pub fn all(depth: u8) -> impl Iterator<Item = Self> {
        let shift = 64_u32.saturating_sub(depth.into());
        let last = u64::MAX.checked_shr(shift).unwrap_or(0);
        (0..=last).map(move |prefix| Self { depth, prefix })
    }

    pub fn holds(self, agent: AgentId) -> bool {
        Self::of(agent, self.depth) == self
    }
}

/// The finalizer of `SplitMix64`. It is fixed, so every node and version places an agent alike, and it
/// spreads consecutive ids.
fn hash(agent: AgentId) -> u64 {
    let mut hash = agent.0;
    hash = (hash ^ (hash >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    hash = (hash ^ (hash >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    hash ^ (hash >> 31)
}

/// What one partition sends another. The caller carries it to the serving leader of `to` (see
/// [`Runtime::deliver`](crate::Runtime::deliver)), and may lose or repeat it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mail {
    /// The `seq`th message `from` has sent `to`, for `agent`.
    Message {
        from: Partition,
        to: Partition,
        seq: u64,
        agent: AgentId,
        letter: Letter,
    },
    /// `from` has taken the messages `to` sent it, through the `through`th, and has had the room
    /// for each tenant in `rooms` since.
    Ack {
        from: Partition,
        to: Partition,
        through: u64,
        rooms: Vec<(TenantId, u64)>,
    },
    /// `from` holds messages for agents of `tenants` until `to` says it has room for them.
    Blocked {
        from: Partition,
        to: Partition,
        tenants: Vec<TenantId>,
    },
}

/// What a message between partitions carries to its agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Letter {
    /// A message `sender` sent through its `handle`, which becomes an event if it is taken.
    Sent {
        sender: AgentId,
        handle: Handle,
        message: Vec<u8>,
    },
    /// A message the agent sent through its `handle`, which the partition of its target refused.
    Bounced { handle: Handle, message: Vec<u8> },
}

impl Mail {
    pub fn to(&self) -> Partition {
        match self {
            Self::Message { to, .. } | Self::Ack { to, .. } | Self::Blocked { to, .. } => *to,
        }
    }
}

/// What a partition may send another for a tenant's agents before it hears how much room the
/// tenant has there, as HTTP/2 lets a stream send 64 KiB before its first window update.
const FIRST_CREDIT: u64 = 64 << 10;

/// One partition's channels with the others.
#[derive(Debug)]
pub(crate) struct Channels {
    here: Partition,
    /// All messages kept here, including bounces and unacknowledged sends.
    bytes: usize,
    sent: BTreeMap<Partition, Outbox>,
    taken: BTreeMap<Partition, Inbox>,
    /// What each tenant's agents have sent that waits for credit, as [`footprint`] counts it.
    held: BTreeMap<TenantId, usize>,
}

#[derive(Debug, Default)]
struct Outbox {
    last: u64,
    /// Only the prefix released by committed log entries can be retransmitted or acknowledged.
    released: u64,
    /// The last message acknowledged.
    acked: u64,
    /// By sequence number, oldest first.
    unacked: VecDeque<Unacked>,
    /// By the tenant of the agents its messages are for.
    credits: BTreeMap<TenantId, Credit>,
}

#[derive(Debug)]
struct Unacked {
    seq: u64,
    /// The tenant whose credit the message used. A bounce uses none.
    tenant: Option<TenantId>,
    agent: AgentId,
    letter: Letter,
}

/// How much a partition may send another for one tenant's agents. It counts what the messages
/// will take of memory there, from the start of the channel, as QUIC counts stream offsets.
#[derive(Debug)]
struct Credit {
    sent: u64,
    acked: u64,
    /// How far `sent` may go: what was acknowledged when the receiver last said how much room the
    /// tenant has, plus that room.
    limit: u64,
    /// Messages journaled but not sent yet, oldest first, each with its sender's tenant and the
    /// agent it is for.
    held: VecDeque<(TenantId, AgentId, Letter)>,
}

#[derive(Debug, Default)]
struct Inbox {
    /// The last message taken. On the leader it may not have committed.
    last: u64,
    /// The last message acknowledged, which has committed.
    acked: u64,
}

/// A piece of a partition's channels, as a snapshot keeps it. Restored in the order
/// [`Channels::snapshot`] gives them, the pieces rebuild the channels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ChannelRecord {
    /// The channel to `to`, which has had its messages through the `acked`th acknowledged.
    Outbox { to: Partition, acked: u64 },
    /// The next message on the channel to `agent`'s partition, which isn't acknowledged yet. It
    /// used the credit of `tenant`, unless it is a bounce.
    Unacked {
        tenant: Option<TenantId>,
        agent: AgentId,
        letter: Letter,
    },
    /// What the channel to `to` has sent and had acknowledged for agents of `tenant`, and how far
    /// it may send.
    Credit {
        to: Partition,
        tenant: TenantId,
        sent: u64,
        acked: u64,
        limit: u64,
    },
    /// The next message an agent of `tenant` sent `agent`, an agent of `to_tenant`, held for
    /// credit.
    Held {
        tenant: TenantId,
        agent: AgentId,
        to_tenant: TenantId,
        letter: Letter,
    },
    /// The channel from `from`, which has taken its messages through the `last`th.
    Inbox { from: Partition, last: u64 },
}

/// What a partition does with a message it is sent.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Admission {
    /// Take it: it is the next in order.
    Take,
    /// It was taken before. Acknowledge it again, if that has committed.
    Taken { acked: Option<u64> },
    /// An earlier message is missing, so drop it. The sender will send both again.
    Early,
}

impl Channels {
    pub(crate) fn new(here: Partition) -> Self {
        Self {
            here,
            bytes: 0,
            sent: BTreeMap::new(),
            taken: BTreeMap::new(),
            held: BTreeMap::new(),
        }
    }

    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    /// Sends `letter`, which an agent of `tenant` sent to `agent`, an agent of `to_tenant` in
    /// another partition, and keeps it until it is acknowledged. Holds it instead, and returns
    /// nothing, until `to_tenant` has credit for it and nothing held before it.
    pub(crate) fn send(
        &mut self,
        tenant: TenantId,
        agent: AgentId,
        to_tenant: TenantId,
        letter: Letter,
    ) -> Option<Mail> {
        self.bytes += envelope(letter.message());
        let to = Partition::of(agent, self.here.depth);
        let outbox = self.sent.entry(to).or_default();
        let credit = outbox.credits.entry(to_tenant).or_insert_with(Credit::new);
        if credit.must_wait() {
            *self.held.entry(tenant).or_default() += footprint(letter.message());
            credit.held.push_back((tenant, agent, letter));
            return None;
        }
        credit.sent += cost(&letter);
        Some(outbox.push(self.here, to, agent, Some(to_tenant), letter))
    }

    /// Sends `message` back to `agent`, who sent it through its `handle`, and keeps it until it is
    /// acknowledged. A bounce never waits for credit: its room was taken when it was sent.
    pub(crate) fn bounce(&mut self, agent: AgentId, handle: Handle, message: Vec<u8>) -> Mail {
        self.bytes += envelope(&message);
        let to = Partition::of(agent, self.here.depth);
        let outbox = self.sent.entry(to).or_default();
        outbox.push(
            self.here,
            to,
            agent,
            None,
            Letter::Bounced { handle, message },
        )
    }

    /// Whether a message for `agent`, an agent of `tenant` in another partition, would be held.
    pub(crate) fn must_wait(&self, agent: AgentId, tenant: TenantId) -> bool {
        let to = Partition::of(agent, self.here.depth);
        self.sent
            .get(&to)
            .and_then(|outbox| outbox.credits.get(&tenant))
            .is_some_and(Credit::must_wait)
    }

    /// What `tenant`'s agents have sent that waits for credit.
    pub(crate) fn held(&self, tenant: TenantId) -> usize {
        self.held.get(&tenant).copied().unwrap_or(0)
    }

    /// Whether `to` acknowledging through `through`, with `rooms`, retires messages or gives
    /// credit. An acknowledgement older than one taken already changes nothing.
    pub(crate) fn is_new_ack(
        &self,
        to: Partition,
        through: u64,
        rooms: &[(TenantId, u64)],
    ) -> bool {
        self.sent.get(&to).is_some_and(|outbox| {
            let gives = |&(tenant, room): &(TenantId, u64)| {
                let credit = outbox.credits.get(&tenant);
                credit.is_some_and(|credit| credit.acked.saturating_add(room) > credit.limit)
            };
            (outbox.acked..=outbox.released).contains(&through)
                && (through > outbox.acked || rooms.iter().any(gives))
        })
    }

    /// Retires what `to` has acknowledged, takes the credit it gives, and returns the messages
    /// that credit sends.
    pub(crate) fn acknowledge(
        &mut self,
        to: Partition,
        through: u64,
        rooms: &[(TenantId, u64)],
    ) -> Vec<Mail> {
        let Some(outbox) = self.sent.get_mut(&to) else {
            return Vec::new();
        };
        while let Some(unacked) = outbox
            .unacked
            .pop_front_if(|unacked| unacked.seq <= through)
        {
            self.bytes -= envelope(unacked.letter.message());
            if let Some(tenant) = unacked.tenant {
                let credit = outbox.credits.get_mut(&tenant);
                credit
                    .expect("a message sent on credit has its credit")
                    .acked += cost(&unacked.letter);
            }
        }
        outbox.acked = outbox.acked.max(through);
        if outbox.unacked.is_empty() && outbox.unacked.capacity() > 16 {
            outbox.unacked = VecDeque::new();
        }
        for &(tenant, room) in rooms {
            if let Some(credit) = outbox.credits.get_mut(&tenant) {
                credit.limit = credit.limit.max(credit.acked.saturating_add(room));
            }
        }
        let mut sendable = Vec::new();
        for (&to_tenant, credit) in &mut outbox.credits {
            while credit.sent < credit.limit
                && let Some((tenant, agent, letter)) = credit.held.pop_front()
            {
                let held = self.held.get_mut(&tenant).expect("held mail is counted");
                *held -= footprint(letter.message());
                credit.sent += cost(&letter);
                sendable.push((to_tenant, agent, letter));
            }
            if credit.held.is_empty() && credit.held.capacity() > 16 {
                credit.held = VecDeque::new();
            }
        }
        sendable
            .into_iter()
            .map(|(to_tenant, agent, letter)| {
                outbox.push(self.here, to, agent, Some(to_tenant), letter)
            })
            .collect()
    }

    pub(crate) fn admit(&self, from: Partition, seq: u64) -> Admission {
        let inbox = self.taken.get(&from);
        let last = inbox.map_or(0, |inbox| inbox.last);
        if seq == last + 1 {
            Admission::Take
        } else if seq <= last {
            let acked = inbox.map_or(0, |inbox| inbox.acked);
            Admission::Taken {
                acked: (seq <= acked).then_some(acked),
            }
        } else {
            Admission::Early
        }
    }

    pub(crate) fn take(&mut self, from: Partition, seq: u64) {
        self.taken.entry(from).or_default().last = seq;
    }

    /// Notes that the acknowledgement through `through` has committed and is being sent.
    pub(crate) fn acked(&mut self, from: Partition, through: u64) {
        let inbox = self.taken.entry(from).or_default();
        inbox.acked = inbox.acked.max(through);
    }

    /// The last message from `from` whose acknowledgement has committed.
    pub(crate) fn acknowledged(&self, from: Partition) -> u64 {
        self.taken.get(&from).map_or(0, |inbox| inbox.acked)
    }

    pub(crate) fn release(&mut self, to: Partition, seq: u64) {
        let outbox = self
            .sent
            .get_mut(&to)
            .expect("the committed message has an outbox");
        debug_assert_eq!(seq, outbox.released + 1);
        outbox.released = seq;
    }

    pub(crate) fn unacked(&self) -> impl Iterator<Item = Mail> {
        let here = self.here;
        self.sent.iter().flat_map(move |(&to, outbox)| {
            let unacked = outbox
                .unacked
                .iter()
                .take_while(|item| item.seq <= outbox.released);
            unacked.map(move |unacked| unacked.mail(here, to))
        })
    }

    /// A probe to each partition that this one holds messages for, which asks for credit. Sent
    /// again and again while messages wait, as TCP probes a zero window, so a lost answer can't
    /// leave them waiting for good.
    pub(crate) fn blocked(&self) -> impl Iterator<Item = Mail> {
        self.sent.iter().filter_map(|(&to, outbox)| {
            let credits = outbox.credits.iter();
            let tenants: Vec<TenantId> = credits
                .filter(|(_, credit)| !credit.held.is_empty())
                .map(|(&tenant, _)| tenant)
                .collect();
            (!tenants.is_empty()).then_some(Mail::Blocked {
                from: self.here,
                to,
                tenants,
            })
        })
    }

    /// What a new leader sends: every unacknowledged message again, and an acknowledgement of
    /// everything taken, which has all committed by the time a leader serves.
    pub(crate) fn lead(&mut self) -> Vec<Mail> {
        for outbox in self.sent.values_mut() {
            outbox.released = outbox.last;
        }
        let here = self.here;
        let acks = self.taken.iter_mut().map(|(&from, inbox)| {
            inbox.acked = inbox.last;
            Mail::Ack {
                from: here,
                to: from,
                through: inbox.last,
                rooms: Vec::new(),
            }
        });
        let mut mail: Vec<Mail> = acks.collect();
        mail.extend(self.unacked());
        mail
    }

    /// The channels as records that rebuild them, without what only a leader knows: which
    /// acknowledgements it has sent.
    pub(crate) fn snapshot(&self) -> Vec<ChannelRecord> {
        let mut records = Vec::new();
        for (&to, outbox) in &self.sent {
            let acked = outbox.acked;
            records.push(ChannelRecord::Outbox { to, acked });
            for unacked in &outbox.unacked {
                records.push(ChannelRecord::Unacked {
                    tenant: unacked.tenant,
                    agent: unacked.agent,
                    letter: unacked.letter.clone(),
                });
            }
            for (&to_tenant, credit) in &outbox.credits {
                records.push(ChannelRecord::Credit {
                    to,
                    tenant: to_tenant,
                    sent: credit.sent,
                    acked: credit.acked,
                    limit: credit.limit,
                });
                for (tenant, agent, letter) in &credit.held {
                    records.push(ChannelRecord::Held {
                        tenant: *tenant,
                        agent: *agent,
                        to_tenant,
                        letter: letter.clone(),
                    });
                }
            }
        }
        for (&from, inbox) in &self.taken {
            let last = inbox.last;
            records.push(ChannelRecord::Inbox { from, last });
        }
        records
    }

    /// Restores a piece of the channels that [`Channels::snapshot`] gave.
    pub(crate) fn restore(&mut self, record: ChannelRecord) {
        match record {
            ChannelRecord::Outbox { to, acked } => {
                let outbox = Outbox {
                    last: acked,
                    acked,
                    ..Outbox::default()
                };
                self.sent.insert(to, outbox);
            }
            ChannelRecord::Unacked {
                tenant,
                agent,
                letter,
            } => {
                self.bytes += envelope(letter.message());
                let to = Partition::of(agent, self.here.depth);
                let outbox = self.sent.entry(to).or_default();
                outbox.push(self.here, to, agent, tenant, letter);
            }
            ChannelRecord::Credit {
                to,
                tenant,
                sent,
                acked,
                limit,
            } => {
                let credit = Credit {
                    sent,
                    acked,
                    limit,
                    held: VecDeque::new(),
                };
                let outbox = self.sent.entry(to).or_default();
                outbox.credits.insert(tenant, credit);
            }
            ChannelRecord::Held {
                tenant,
                agent,
                to_tenant,
                letter,
            } => {
                self.bytes += envelope(letter.message());
                *self.held.entry(tenant).or_default() += footprint(letter.message());
                let to = Partition::of(agent, self.here.depth);
                let credits = &mut self.sent.entry(to).or_default().credits;
                let credit = credits.entry(to_tenant).or_insert_with(Credit::new);
                credit.held.push_back((tenant, agent, letter));
            }
            ChannelRecord::Inbox { from, last } => {
                self.taken.insert(from, Inbox { last, acked: 0 });
            }
        }
    }
}

impl Outbox {
    /// Gives `letter`, for `agent` in partition `to`, the next sequence number, and keeps it.
    fn push(
        &mut self,
        from: Partition,
        to: Partition,
        agent: AgentId,
        tenant: Option<TenantId>,
        letter: Letter,
    ) -> Mail {
        self.last += 1;
        let unacked = Unacked {
            seq: self.last,
            tenant,
            agent,
            letter,
        };
        let mail = unacked.mail(from, to);
        self.unacked.push_back(unacked);
        mail
    }
}

/// The partition budget includes routing metadata even when a message is still local.
pub(crate) fn envelope(message: &[u8]) -> usize {
    footprint(message) + crate::agent::ROUTING_BYTES
}

impl Unacked {
    fn mail(&self, from: Partition, to: Partition) -> Mail {
        Mail::Message {
            from,
            to,
            seq: self.seq,
            agent: self.agent,
            letter: self.letter.clone(),
        }
    }
}

impl Credit {
    fn new() -> Self {
        Self {
            sent: 0,
            acked: 0,
            limit: FIRST_CREDIT,
            held: VecDeque::new(),
        }
    }

    /// Whether the next message must wait. One may go while any credit is left, however big it
    /// is, so a message bigger than the room still goes once the room is free.
    fn must_wait(&self) -> bool {
        !self.held.is_empty() || self.sent >= self.limit
    }
}

impl Letter {
    pub(crate) fn message(&self) -> &[u8] {
        let (Self::Sent { message, .. } | Self::Bounced { message, .. }) = self;
        message
    }
}

/// What a letter takes of its tenant's credit: what it will take of memory as an event.
fn cost(letter: &Letter) -> u64 {
    footprint(letter.message()) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_channel_charge_survives_a_snapshot_until_each_letter_is_retired() {
        let here = Partition::of(AgentId(0), 1);
        let agent = AgentId(2);
        let there = Partition::of(agent, 1);
        let mut channels = Channels::new(here);
        let tenant = TenantId(1);
        let letter = Letter::Sent {
            sender: AgentId(0),
            handle: Handle(1),
            message: vec![0; 64 << 10],
        };
        let cost = envelope(letter.message());
        assert!(
            channels
                .send(tenant, agent, tenant, letter.clone())
                .is_some()
        );
        assert!(channels.send(tenant, agent, tenant, letter).is_none());
        channels.bounce(agent, Handle(1), vec![1]);
        let mut restored = Channels::new(here);
        for record in channels.snapshot() {
            restored.restore(record);
        }
        assert_eq!(restored.bytes(), cost * 2 + envelope(&[1]));
        restored.acknowledge(there, 2, &[(tenant, FIRST_CREDIT)]);
        assert_eq!(restored.bytes(), cost);
        restored.acknowledge(there, 3, &[]);
        assert_eq!(restored.bytes(), 0);
    }

    #[test]
    fn partitions_split_consecutive_ids_evenly() {
        let mut agents = [0; 4];
        for id in 0..4000 {
            let partition = Partition::of(AgentId(id), 2);
            assert!(partition.holds(AgentId(id)));
            assert!(Partition::ALL.holds(AgentId(id)));
            assert!(Partition::all(2).any(|each| each == partition));
            agents[usize::try_from(partition.prefix).unwrap()] += 1;
        }
        assert!(
            agents.iter().all(|&count| (900..1100).contains(&count)),
            "{agents:?}"
        );
    }

    #[test]
    fn messages_are_taken_once_and_in_order() {
        let from = Partition::of(AgentId(0), 1);
        let mut channels = Channels::new(Partition::ALL);
        assert_eq!(channels.admit(from, 2), Admission::Early);
        assert_eq!(channels.admit(from, 1), Admission::Take);
        channels.take(from, 1);
        assert_eq!(channels.admit(from, 1), Admission::Taken { acked: None });
        channels.acked(from, 1);
        assert_eq!(channels.admit(from, 1), Admission::Taken { acked: Some(1) });
        assert_eq!(channels.admit(from, 2), Admission::Take);
    }

    const SENDER: TenantId = TenantId(1);
    const RECEIVER: TenantId = TenantId(2);

    /// Channels from partition 0 of 2, and an agent in the other.
    fn channels() -> (Channels, AgentId, Partition) {
        let here = Partition::of(AgentId(0), 1);
        let agent = (1..100)
            .map(AgentId)
            .find(|&agent| !here.holds(agent))
            .unwrap();
        (Channels::new(here), agent, Partition::of(agent, 1))
    }

    fn letter(message: &[u8]) -> Letter {
        Letter::Sent {
            sender: AgentId(0),
            handle: Handle(1),
            message: message.to_vec(),
        }
    }

    #[test]
    fn a_message_is_kept_until_acknowledged() {
        let (mut channels, agent, to) = channels();
        channels.send(SENDER, agent, RECEIVER, letter(b"1"));
        let second = channels.send(SENDER, agent, RECEIVER, letter(b"2"));
        assert!(channels.unacked().next().is_none());
        assert!(!channels.is_new_ack(to, 1, &[]));
        channels.release(to, 1);
        assert_eq!(channels.unacked().count(), 1);
        assert!(!channels.is_new_ack(to, 3, &[]), "never sent");
        assert!(channels.is_new_ack(to, 1, &[]));
        channels.acknowledge(to, 1, &[]);
        assert!(!channels.is_new_ack(to, 1, &[]), "retired already");
        assert!(
            !channels.is_new_ack(to, 0, &[(RECEIVER, 1 << 20)]),
            "older than one taken"
        );
        assert_eq!(channels.lead(), [second.unwrap()]);
    }

    #[test]
    fn messages_wait_for_room_and_go_in_order_once_there_is_some() {
        let (mut channels, agent, to) = channels();
        let first = letter(&vec![0; 64 << 10]);
        assert!(channels.send(SENDER, agent, RECEIVER, first).is_some());
        assert_eq!(channels.send(SENDER, agent, RECEIVER, letter(b"2")), None);
        assert_eq!(channels.send(SENDER, agent, RECEIVER, letter(b"3")), None);
        assert!(channels.must_wait(agent, RECEIVER));
        assert!(
            !channels.must_wait(agent, SENDER),
            "each tenant's credit is its own"
        );
        assert_eq!(channels.held(SENDER), 2 * footprint(b"2"));
        let probe = Mail::Blocked {
            from: channels.here,
            to,
            tenants: vec![RECEIVER],
        };
        assert_eq!(channels.blocked().collect::<Vec<_>>(), [probe]);
        let bounce = channels.bounce(agent, Handle(1), b"back".to_vec());
        assert!(
            matches!(bounce, Mail::Message { seq: 2, .. }),
            "a bounce never waits"
        );

        channels.release(to, 1);
        assert!(channels.acknowledge(to, 1, &[(RECEIVER, 0)]).is_empty());
        assert!(
            !channels.is_new_ack(to, 1, &[(RECEIVER, 0)]),
            "no more room than before"
        );
        assert!(channels.is_new_ack(to, 1, &[(RECEIVER, 1)]));
        let sent = channels.acknowledge(to, 1, &[(RECEIVER, 1)]);
        assert!(
            matches!(&sent[..], [Mail::Message { seq: 3, letter: sent, .. }] if *sent == letter(b"2")),
            "one message goes however big, while any room is left"
        );
        let sent = channels.acknowledge(to, 3, &[(RECEIVER, 1 << 20)]);
        assert!(matches!(&sent[..], [Mail::Message { seq: 4, .. }]));
        assert_eq!(channels.held(SENDER), 0);
        assert_eq!(channels.blocked().count(), 0);
    }

    #[test]
    fn channels_restored_from_a_snapshot_are_the_same() {
        let (mut channels, agent, to) = channels();
        channels.send(SENDER, agent, RECEIVER, letter(b"1"));
        channels.send(SENDER, agent, RECEIVER, letter(&vec![0; 64 << 10]));
        channels.send(SENDER, agent, RECEIVER, letter(b"held"));
        channels.bounce(agent, Handle(1), b"back".to_vec());
        channels.acknowledge(to, 1, &[(RECEIVER, 0)]);
        channels.take(to, 5);

        let mut restored = Channels::new(channels.here);
        for record in channels.snapshot() {
            restored.restore(record);
        }
        assert_eq!(format!("{restored:?}"), format!("{channels:?}"));
    }
}
