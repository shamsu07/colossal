//! Partitions: how agents are spread over Raft groups, and the channels that carry messages between
//! groups (L3, L4-D2). No I/O.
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

use std::collections::{BTreeMap, VecDeque};

use crate::agent::{AgentId, Handle};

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
    /// `from` has taken the messages `to` sent it, through the `through`th.
    Ack {
        from: Partition,
        to: Partition,
        through: u64,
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
            Self::Message { to, .. } | Self::Ack { to, .. } => *to,
        }
    }
}

/// One partition's channels with the others.
#[derive(Debug)]
pub(crate) struct Channels {
    here: Partition,
    sent: BTreeMap<Partition, Outbox>,
    taken: BTreeMap<Partition, Inbox>,
}

#[derive(Debug, Default)]
struct Outbox {
    last: u64,
    /// By sequence number, oldest first.
    unacked: VecDeque<(u64, Mail)>,
}

#[derive(Debug, Default)]
struct Inbox {
    /// The last message taken. On the leader it may not have committed.
    last: u64,
    /// The last message acknowledged, which has committed.
    acked: u64,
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
            sent: BTreeMap::new(),
            taken: BTreeMap::new(),
        }
    }

    /// Keeps `letter` for `agent`, who is in another partition, until it is acknowledged.
    pub(crate) fn send(&mut self, agent: AgentId, letter: Letter) -> Mail {
        let to = Partition::of(agent, self.here.depth);
        let outbox = self.sent.entry(to).or_default();
        outbox.last += 1;
        let mail = Mail::Message {
            from: self.here,
            to,
            seq: outbox.last,
            agent,
            letter,
        };
        outbox.unacked.push_back((outbox.last, mail.clone()));
        mail
    }

    /// Whether `to` acknowledging through `through` retires messages that were sent and not yet
    /// acknowledged.
    pub(crate) fn is_new_ack(&self, to: Partition, through: u64) -> bool {
        self.sent.get(&to).is_some_and(|outbox| {
            through <= outbox.last
                && outbox
                    .unacked
                    .front()
                    .is_some_and(|&(seq, _)| seq <= through)
        })
    }

    pub(crate) fn retire(&mut self, to: Partition, through: u64) {
        if let Some(outbox) = self.sent.get_mut(&to) {
            while outbox
                .unacked
                .front()
                .is_some_and(|&(seq, _)| seq <= through)
            {
                outbox.unacked.pop_front();
            }
        }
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

    pub(crate) fn unacked(&self) -> impl Iterator<Item = &Mail> {
        self.sent
            .values()
            .flat_map(|outbox| &outbox.unacked)
            .map(|(_, mail)| mail)
    }

    /// What a new leader sends: every unacknowledged message again, and an acknowledgement of
    /// everything taken, which has all committed by the time a leader serves.
    pub(crate) fn lead(&mut self) -> Vec<Mail> {
        let here = self.here;
        let acks = self.taken.iter_mut().map(|(&from, inbox)| {
            inbox.acked = inbox.last;
            Mail::Ack {
                from: here,
                to: from,
                through: inbox.last,
            }
        });
        let mut mail: Vec<Mail> = acks.collect();
        mail.extend(self.unacked().cloned());
        mail
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn a_message_is_kept_until_acknowledged() {
        let here = Partition::of(AgentId(0), 1);
        let agent = (1..100)
            .map(AgentId)
            .find(|&agent| !here.holds(agent))
            .unwrap();
        let to = Partition::of(agent, 1);
        let mut channels = Channels::new(here);
        let letter = |message: &[u8]| Letter::Sent {
            sender: AgentId(0),
            handle: Handle(1),
            message: message.to_vec(),
        };
        channels.send(agent, letter(b"1"));
        let second = channels.send(agent, letter(b"2"));
        assert!(!channels.is_new_ack(to, 3), "never sent");
        assert!(channels.is_new_ack(to, 1));
        channels.retire(to, 1);
        assert!(!channels.is_new_ack(to, 1), "retired already");
        assert_eq!(channels.lead(), [second]);
    }
}
