//! The contents of a log entry: events queued for agents, input from outside, steps agents ran,
//! capabilities granted to them, and the partition's traffic with other partitions: messages sent,
//! messages taken or refused, and acknowledgements.
//!
//! A snapshot is records too: ones that rebuild a partition's state from nothing, as Redis rewrites
//! its append-only file as the commands that make its data. Snapshots include channel state,
//! agent revisions, pending results and retry keys. A snapshot that embedded callers send also
//! carries the agent values from the store, which the TCP server sends apart.
//!
//! An entry is a sequence of length-prefixed records: a kind byte, then the record's body.
//! Integers are little-endian; byte strings carry a `u64` length. Workers are sent steps in the
//! same encoding, and processes frame what they send each other as a byte string.

mod decode;
mod fields;
#[cfg(test)]
mod tests;

pub(crate) use decode::decode;
use fields::put_ran;
pub(crate) use fields::{
    Reader, decode_inputs, decode_outcome, decode_step, encode_inputs, encode_outcome, encode_step,
    put_bytes, put_event, put_letter, put_partition, put_response, put_rooms, put_u64s, read_frame,
    write_frame,
};

use std::{fmt, io};

use crate::Result;
use crate::agent::{AgentId, Event, Handle, Ran, Response, State, Step, TenantId};
use crate::partition::{ChannelRecord, Partition};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Record {
    /// The code and owner allowed to process this agent's history.
    Binding(AgentId, TenantId, [u8; 32]),
    /// For an agent of this partition, or an event to send one elsewhere.
    Agent(AgentId, AgentRecord),
    /// `sender`, an agent of `tenant`, sent `message` through its `handle` to `to`, an agent of
    /// `to_tenant` in another partition.
    Sent {
        sender: AgentId,
        tenant: TenantId,
        handle: Handle,
        to: AgentId,
        to_tenant: TenantId,
        message: Vec<u8>,
    },
    /// The `seq`th message from partition `from`, taken: an event for `agent`.
    Received {
        from: Partition,
        seq: u64,
        agent: AgentId,
        event: Event,
    },
    /// The `seq`th message from partition `from`, which `sender` sent through its `handle`,
    /// refused: it goes back as a bounce.
    Refused {
        from: Partition,
        seq: u64,
        sender: AgentId,
        handle: Handle,
        message: Vec<u8>,
    },
    /// Partition `to` has taken this one's messages through the `through`th, and has had the
    /// room for each tenant in `rooms` since.
    Acked {
        to: Partition,
        through: u64,
        rooms: Vec<(TenantId, u64)>,
    },
    /// An event from outside the cluster for `agent`, taken only if no recent input had the same
    /// `request`.
    Input {
        request: RequestId,
        agent: AgentId,
        event: Vec<u8>,
    },
    /// A previous input or grant, and the handle a grant returned.
    Request {
        request: RequestId,
        digest: [u8; 32],
        handle: Option<Handle>,
    },
    Channel(ChannelRecord),
}

/// Names one input from outside the cluster, so that sending it again takes it once.
/// Random, so clients need not coordinate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RequestId(pub u128);

impl RequestId {
    pub fn random() -> Result<Self> {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(io::Error::other)?;
        Ok(Self(u128::from_le_bytes(bytes)))
    }
}

impl fmt::Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:032x}", self.0)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AgentRecord {
    Event(Event),
    /// What came of the sole outstanding call, before its continuation starts.
    Response(Response),
    /// The outcome of the sole outstanding call needs reconciliation.
    Uncertain,
    /// An operator settled the sole outstanding call.
    Settled(Settled),
    /// The agent's next step.
    Ran(Ran),
    /// A reproduced worker answer whose effects were refused by the leader's resource budget.
    Rejected(Ran),
    /// A step of the open invocation, in a snapshot.
    Step(Step),
    /// A capability to reach `target`, an agent of `tenant`.
    Grant {
        handle: Handle,
        target: AgentId,
        tenant: TenantId,
    },
    /// What the agent's finished invocations wrote, as the leader's store held it.
    State(State),
}

/// What an operator found out about a call.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Settled {
    /// `None` on a cluster that doesn't authenticate its clients.
    pub(crate) by: Option<u64>,
    /// Nanoseconds since the Unix epoch.
    pub(crate) time: i64,
    pub(crate) response: Response,
}

/// What a record holds: the byte after its length.
mod kind {
    pub(super) const EVENT: u8 = 0;
    pub(super) const STEP: u8 = 1;
    pub(super) const GRANT: u8 = 2;
    pub(super) const RECEIVED: u8 = 3;
    pub(super) const ACKED: u8 = 4;
    pub(super) const INPUT: u8 = 5;
    pub(super) const SENT: u8 = 6;
    pub(super) const REFUSED: u8 = 7;
    pub(super) const STATE: u8 = 8;
    pub(super) const REQUEST: u8 = 9;
    pub(super) const OUTBOX: u8 = 10;
    pub(super) const UNACKED: u8 = 11;
    pub(super) const CREDIT: u8 = 12;
    pub(super) const HELD: u8 = 13;
    pub(super) const INBOX: u8 = 14;
    pub(super) const BINDING: u8 = 15;
    pub(super) const ANSWER: u8 = 16;
    pub(super) const UNCERTAIN: u8 = 17;
    /// A whole step, as logs of profile 2 hold it.
    pub(super) const OLD_REJECTED: u8 = 18;
    pub(super) const RAN: u8 = 19;
    pub(super) const REJECTED: u8 = 20;
    pub(super) const FAILED: u8 = 21;
    pub(super) const SETTLED: u8 = 22;
}

/// One entry's records, encoded as they are added.
#[derive(Default)]
pub(crate) struct Batch(Vec<u8>);

impl Batch {
    pub(crate) fn with_capacity(bytes: usize) -> Self {
        Self(Vec::with_capacity(bytes))
    }

    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    /// Encodes a record in place, and fills in its length once `body` has written it.
    fn append(&mut self, kind: u8, body: impl FnOnce(&mut Vec<u8>)) {
        let start = self.0.len();
        self.0.extend([0; 8]);
        self.0.push(kind);
        body(&mut self.0);
        let len = (self.0.len() - start - 8) as u64;
        self.0[start..start + 8].copy_from_slice(&len.to_le_bytes());
    }

    pub(crate) fn append_binding(&mut self, agent: AgentId, tenant: TenantId, revision: [u8; 32]) {
        self.append(kind::BINDING, |out| {
            put_u64s(out, [agent.0, tenant.0]);
            out.extend(revision);
        });
    }

    pub(crate) fn append_uncertain(&mut self, agent: AgentId) {
        self.append(kind::UNCERTAIN, |out| put_u64s(out, [agent.0]));
    }

    pub(crate) fn append_response(&mut self, agent: AgentId, response: &Response) {
        let (kind, bytes) = match response {
            Response::Answer(result) => (kind::ANSWER, result.as_slice()),
            Response::Failed(reason) => (kind::FAILED, reason.as_bytes()),
        };
        self.append(kind, |out| {
            put_u64s(out, [agent.0]);
            put_bytes(out, bytes);
        });
    }

    pub(crate) fn append_settled(&mut self, agent: AgentId, settled: &Settled) {
        self.append(kind::SETTLED, |out| {
            put_u64s(out, [agent.0]);
            out.extend(settled.time.to_le_bytes());
            put_response(out, &settled.response);
            if let Some(by) = settled.by {
                put_u64s(out, [by]);
            }
        });
    }

    pub(crate) fn append_event(&mut self, agent: AgentId, event: &Event) {
        self.append(kind::EVENT, |out| {
            put_u64s(out, [agent.0]);
            put_event(out, event);
        });
    }

    pub(crate) fn append_step(&mut self, agent: AgentId, step: &Step) {
        self.append(kind::STEP, |out| {
            put_u64s(out, [agent.0]);
            encode_step(out, step);
        });
    }

    pub(crate) fn append_ran(&mut self, agent: AgentId, ran: &Ran) {
        self.append(kind::RAN, |out| {
            put_u64s(out, [agent.0]);
            put_ran(out, ran);
        });
    }

    pub(crate) fn append_rejected(&mut self, agent: AgentId, ran: &Ran) {
        self.append(kind::REJECTED, |out| {
            put_u64s(out, [agent.0]);
            put_ran(out, ran);
        });
    }

    pub(crate) fn append_grant(
        &mut self,
        agent: AgentId,
        handle: Handle,
        target: AgentId,
        tenant: TenantId,
    ) {
        self.append(kind::GRANT, |out| {
            put_u64s(out, [agent.0, handle.0, target.0, tenant.0]);
        });
    }

    pub(crate) fn append_received(
        &mut self,
        from: Partition,
        seq: u64,
        agent: AgentId,
        event: &Event,
    ) {
        self.append(kind::RECEIVED, |out| {
            put_partition(out, from);
            put_u64s(out, [seq, agent.0]);
            put_event(out, event);
        });
    }

    pub(crate) fn append_sent(
        &mut self,
        (sender, tenant): (AgentId, TenantId),
        handle: Handle,
        (to, to_tenant): (AgentId, TenantId),
        message: &[u8],
    ) {
        self.append(kind::SENT, |out| {
            put_u64s(out, [sender.0, tenant.0, handle.0, to.0, to_tenant.0]);
            put_bytes(out, message);
        });
    }

    #[expect(clippy::too_many_arguments, reason = "step 3 replaces this")]
    pub(crate) fn append_refused(
        &mut self,
        from: Partition,
        seq: u64,
        sender: AgentId,
        handle: Handle,
        message: &[u8],
    ) {
        self.append(kind::REFUSED, |out| {
            put_partition(out, from);
            put_u64s(out, [seq, sender.0, handle.0]);
            put_bytes(out, message);
        });
    }

    pub(crate) fn append_acked(&mut self, to: Partition, through: u64, rooms: &[(TenantId, u64)]) {
        self.append(kind::ACKED, |out| {
            put_partition(out, to);
            put_u64s(out, [through]);
            put_rooms(out, rooms);
        });
    }

    pub(crate) fn append_input(&mut self, request: RequestId, agent: AgentId, event: &[u8]) {
        self.append(kind::INPUT, |out| {
            out.extend(request.0.to_le_bytes());
            put_u64s(out, [agent.0]);
            put_bytes(out, event);
        });
    }

    pub(crate) fn append_state(&mut self, agent: AgentId, state: &State) {
        self.append(kind::STATE, |out| {
            put_u64s(out, [agent.0]);
            for (key, value) in state {
                put_bytes(out, key.as_bytes());
                put_bytes(out, value.as_bytes());
            }
        });
    }

    pub(crate) fn append_agent(&mut self, agent: AgentId, record: &AgentRecord) {
        match record {
            AgentRecord::Event(event) => self.append_event(agent, event),
            AgentRecord::Response(response) => self.append_response(agent, response),
            AgentRecord::Uncertain => self.append_uncertain(agent),
            AgentRecord::Settled(settled) => self.append_settled(agent, settled),
            AgentRecord::Step(step) => self.append_step(agent, step),
            AgentRecord::Ran(ran) => self.append_ran(agent, ran),
            AgentRecord::Rejected(ran) => self.append_rejected(agent, ran),
            AgentRecord::Grant {
                handle,
                target,
                tenant,
            } => self.append_grant(agent, *handle, *target, *tenant),
            AgentRecord::State(state) => self.append_state(agent, state),
        }
    }

    pub(crate) fn append_request(
        &mut self,
        request: RequestId,
        digest: [u8; 32],
        handle: Option<Handle>,
    ) {
        self.append(kind::REQUEST, |out| {
            out.extend(request.0.to_le_bytes());
            out.extend(digest);
            if let Some(handle) = handle {
                put_u64s(out, [handle.0]);
            }
        });
    }

    pub(crate) fn append_channel(&mut self, channel: &ChannelRecord) {
        match channel {
            ChannelRecord::Outbox { to, acked } => self.append(kind::OUTBOX, |out| {
                put_partition(out, *to);
                put_u64s(out, [*acked]);
            }),
            ChannelRecord::Unacked {
                tenant,
                agent,
                letter,
            } => self.append(kind::UNACKED, |out| {
                match tenant {
                    None => out.push(0),
                    Some(tenant) => {
                        out.push(1);
                        put_u64s(out, [tenant.0]);
                    }
                }
                put_u64s(out, [agent.0]);
                put_letter(out, letter);
            }),
            ChannelRecord::Credit {
                to,
                tenant,
                sent,
                acked,
                limit,
            } => self.append(kind::CREDIT, |out| {
                put_partition(out, *to);
                put_u64s(out, [tenant.0, *sent, *acked, *limit]);
            }),
            ChannelRecord::Held {
                tenant,
                agent,
                to_tenant,
                letter,
            } => self.append(kind::HELD, |out| {
                put_u64s(out, [tenant.0, agent.0, to_tenant.0]);
                put_letter(out, letter);
            }),
            ChannelRecord::Inbox { from, last } => self.append(kind::INBOX, |out| {
                put_partition(out, *from);
                put_u64s(out, [*last]);
            }),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub(crate) fn into_bytes(self) -> Vec<u8> {
        self.0
    }
}

/// Bounds the contiguous Raft image. TCP carries key/value rows separately.
pub(crate) const MAX_SNAPSHOT: usize = 256 << 20;

fn state_size(state: &State) -> usize {
    // Outer length, kind, agent, and two length-prefixed strings per pair.
    state
        .iter()
        .fold(17, |n, (key, value)| n + 16 + key.len() + value.len())
}

/// Stop the store scan at the first record that cannot fit. Never send the prefix.
pub(crate) fn append_snapshot_state(out: &mut Vec<u8>, agent: AgentId, state: &State) -> bool {
    if state_size(state) > MAX_SNAPSHOT.saturating_sub(out.len()) {
        return false;
    }
    let mut batch = Batch(std::mem::take(out));
    batch.append_state(agent, state);
    *out = batch.into_bytes();
    true
}

/// Embedded peers and older journals can carry an inline suffix of state records.
/// The network server replaces that suffix with a fresh, pinned store scan.
pub(crate) fn metadata_len(bytes: &[u8]) -> Result<usize> {
    let mut entry = Reader(bytes);
    while !entry.0.is_empty() {
        let offset = bytes.len() - entry.0.len();
        if Reader(entry.bytes()?).byte()? == kind::STATE {
            return Ok(offset);
        }
    }
    Ok(bytes.len())
}
