//! The contents of a log entry: events queued for agents, input from outside, steps agents ran,
//! capabilities granted to them, and the partition's traffic with other partitions: messages sent,
//! messages taken or refused, and acknowledgements.
//!
//! A snapshot is records too: ones that rebuild a partition's state from nothing, as Redis rewrites
//! its append-only file as the commands that make its data. Snapshots include channel state,
//! agent revisions, pending results and retry keys. A snapshot sent over the network also
//! carries the agent values from the store.
//!
//! An entry is a sequence of length-prefixed records: a kind byte, then the record's body.
//! Integers are little-endian; byte strings carry a `u64` length. Workers are sent steps in the
//! same encoding, and processes frame what they send each other as a byte string.

use std::fmt;
use std::io::{self, Read, Write};

use crate::agent::{AgentId, Event, Handle, Output, State, Status, Step, TenantId};
use crate::partition::{ChannelRecord, Letter, Partition};
use crate::{Error, Result};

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

/// Names one input from outside the cluster, so that sending it again takes it once (L4-D6).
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
    /// The answer to the sole outstanding call, before its continuation starts.
    Response(Vec<u8>),
    /// The outcome of the sole outstanding call needs reconciliation.
    Uncertain,
    Step(Step),
    /// A reproduced worker answer whose effects were refused by the leader's resource budget.
    Rejected(Step),
    /// A capability to reach `target`, an agent of `tenant`.
    Grant {
        handle: Handle,
        target: AgentId,
        tenant: TenantId,
    },
    /// What the agent's finished invocations wrote, as the leader's store held it.
    State(State),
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
    pub(super) const RESPONSE: u8 = 16;
    pub(super) const UNCERTAIN: u8 = 17;
    pub(super) const REJECTED: u8 = 18;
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

    pub(crate) fn append_response(&mut self, agent: AgentId, result: &[u8]) {
        self.append(kind::RESPONSE, |out| {
            put_u64s(out, [agent.0]);
            put_bytes(out, result);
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

    pub(crate) fn append_rejected(&mut self, agent: AgentId, step: &Step) {
        self.append(kind::REJECTED, |out| {
            put_u64s(out, [agent.0]);
            encode_step(out, step);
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
            AgentRecord::Response(result) => self.append_response(agent, result),
            AgentRecord::Uncertain => self.append_uncertain(agent),
            AgentRecord::Step(step) => self.append_step(agent, step),
            AgentRecord::Rejected(step) => self.append_rejected(agent, step),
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

pub(crate) fn decode(bytes: &[u8]) -> Result<Vec<Record>> {
    let mut entry = Reader(bytes);
    let mut records = Vec::new();
    while !entry.0.is_empty() {
        let mut record = Reader(entry.bytes()?);
        records.push(match record.byte()? {
            kind::EVENT => {
                Record::Agent(AgentId(record.u64()?), AgentRecord::Event(record.event()?))
            }
            kind::STEP => Record::Agent(
                AgentId(record.u64()?),
                AgentRecord::Step(decode_step(record)?),
            ),
            kind::GRANT => Record::Agent(
                AgentId(record.u64()?),
                AgentRecord::Grant {
                    handle: Handle(record.u64()?),
                    target: AgentId(record.u64()?),
                    tenant: TenantId(record.u64()?),
                },
            ),
            kind::RECEIVED => Record::Received {
                from: record.partition()?,
                seq: record.u64()?,
                agent: AgentId(record.u64()?),
                event: record.event()?,
            },
            kind::ACKED => Record::Acked {
                to: record.partition()?,
                through: record.u64()?,
                rooms: record.rooms()?,
            },
            kind::INPUT => Record::Input {
                request: RequestId(u128::from_le_bytes(record.array()?)),
                agent: AgentId(record.u64()?),
                event: record.bytes()?.to_vec(),
            },
            kind::SENT => Record::Sent {
                sender: AgentId(record.u64()?),
                tenant: TenantId(record.u64()?),
                handle: Handle(record.u64()?),
                to: AgentId(record.u64()?),
                to_tenant: TenantId(record.u64()?),
                message: record.bytes()?.to_vec(),
            },
            kind::REFUSED => Record::Refused {
                from: record.partition()?,
                seq: record.u64()?,
                sender: AgentId(record.u64()?),
                handle: Handle(record.u64()?),
                message: record.bytes()?.to_vec(),
            },
            kind::STATE => {
                let agent = AgentId(record.u64()?);
                let mut state = State::new();
                while !record.0.is_empty() {
                    state.insert(record.string()?, record.string()?);
                }
                Record::Agent(agent, AgentRecord::State(state))
            }
            kind::REQUEST => Record::Request {
                request: RequestId(record.u128()?),
                digest: record.array()?,
                handle: if record.0.is_empty() {
                    None
                } else {
                    Some(Handle(record.u64()?))
                },
            },
            kind @ kind::OUTBOX..=kind::INBOX => Record::Channel(record.channel(kind)?),
            kind::BINDING => Record::Binding(
                AgentId(record.u64()?),
                TenantId(record.u64()?),
                record.array()?,
            ),
            kind::RESPONSE => Record::Agent(
                AgentId(record.u64()?),
                AgentRecord::Response(record.bytes()?.to_vec()),
            ),
            kind::UNCERTAIN => Record::Agent(AgentId(record.u64()?), AgentRecord::Uncertain),
            kind::REJECTED => Record::Agent(
                AgentId(record.u64()?),
                AgentRecord::Rejected(decode_step(record)?),
            ),
            _ => return Err(corrupt("unknown record kind")),
        });
    }
    Ok(records)
}

/// A kind byte, 0 for a message and 1 for a bounce with its handle, then the bytes.
pub(crate) fn put_event(out: &mut Vec<u8>, event: &Event) {
    match event {
        Event::Message(message) => {
            out.push(0);
            put_bytes(out, message);
        }
        Event::Bounced { handle, message } => {
            out.push(1);
            out.extend(handle.0.to_le_bytes());
            put_bytes(out, message);
        }
    }
}

/// A count, then each tenant and its room.
pub(crate) fn put_rooms(out: &mut Vec<u8>, rooms: &[(TenantId, u64)]) {
    out.extend((rooms.len() as u64).to_le_bytes());
    for (tenant, room) in rooms {
        out.extend(tenant.0.to_le_bytes());
        out.extend(room.to_le_bytes());
    }
}

/// A kind byte, 0 for a message sent and 1 for a bounce, then its fields.
pub(crate) fn put_letter(out: &mut Vec<u8>, letter: &Letter) {
    match letter {
        Letter::Sent {
            sender,
            handle,
            message,
        } => {
            out.push(0);
            out.extend(sender.0.to_le_bytes());
            out.extend(handle.0.to_le_bytes());
            put_bytes(out, message);
        }
        Letter::Bounced { handle, message } => {
            out.push(1);
            out.extend(handle.0.to_le_bytes());
            put_bytes(out, message);
        }
    }
}

pub(crate) fn put_partition(out: &mut Vec<u8>, partition: Partition) {
    out.push(partition.depth);
    out.extend(partition.prefix.to_le_bytes());
}

pub(crate) fn encode_step(out: &mut Vec<u8>, step: &Step) {
    encode_inputs(out, step.result.as_deref(), step.time, step.seed);
    encode_outcome(out, step.status, &step.outputs);
}

/// What a step saw: the call result it resumed with, if any, the time and its seed.
pub(crate) fn encode_inputs(out: &mut Vec<u8>, result: Option<&[u8]>, time: i64, seed: [u8; 32]) {
    match result {
        None => out.push(0),
        Some(result) => {
            out.push(1);
            put_bytes(out, result);
        }
    }
    out.extend(time.to_le_bytes());
    out.extend(seed);
}

/// A step's status and outputs, which take the rest of the record.
pub(crate) fn encode_outcome(out: &mut Vec<u8>, status: Status, outputs: &[Output]) {
    out.push(match status {
        Status::Waiting => 0,
        Status::Done => 1,
        Status::Failed => 2,
    });
    for output in outputs {
        match output {
            Output::Put { key, value } => {
                out.push(0);
                put_bytes(out, key.as_bytes());
                put_bytes(out, value.as_bytes());
            }
            Output::Call(request) => {
                out.push(1);
                put_bytes(out, request);
            }
            Output::Send { to, message } => {
                out.push(2);
                out.extend(to.0.to_le_bytes());
                put_bytes(out, message);
            }
        }
    }
}

pub(crate) fn decode_step(mut step: Reader<'_>) -> Result<Step> {
    let (result, time, seed) = decode_inputs(&mut step)?;
    // Unbound, pre-shared journals can predate the count limit. Decode those
    // steps for migration checks without relaxing the worker response limit.
    if step.0.len() > 8 << 20 {
        return Err(corrupt("oversized step outcome"));
    }
    let (status, outputs) = read_outcome(step, usize::MAX)?;
    Ok(Step {
        result,
        time,
        seed,
        status,
        outputs,
    })
}

pub(crate) fn decode_inputs(step: &mut Reader<'_>) -> Result<(Option<Vec<u8>>, i64, [u8; 32])> {
    let result = match step.byte()? {
        0 => None,
        1 => Some(step.bytes()?.to_vec()),
        _ => return Err(corrupt("unknown step input")),
    };
    let time = i64::from_le_bytes(step.array()?);
    Ok((result, time, step.array()?))
}

pub(crate) fn decode_outcome(outcome: Reader<'_>) -> Result<(Status, Vec<Output>)> {
    read_outcome(outcome, crate::agent::MAX_OUTPUTS)
}

fn read_outcome(mut outcome: Reader<'_>, limit: usize) -> Result<(Status, Vec<Output>)> {
    let status = match outcome.byte()? {
        0 => Status::Waiting,
        1 => Status::Done,
        2 => Status::Failed,
        _ => return Err(corrupt("unknown step status")),
    };
    let mut outputs = Vec::new();
    while !outcome.0.is_empty() {
        if outputs.len() == limit {
            return Err(corrupt("too many step outputs"));
        }
        outputs.push(match outcome.byte()? {
            0 => Output::Put {
                key: outcome.string()?,
                value: outcome.string()?,
            },
            1 => Output::Call(outcome.bytes()?.to_vec()),
            2 => Output::Send {
                to: Handle(outcome.u64()?),
                message: outcome.bytes()?.to_vec(),
            },
            _ => return Err(corrupt("unknown output kind")),
        });
    }
    Ok((status, outputs))
}

fn put_u64s<const N: usize>(out: &mut Vec<u8>, fields: [u64; N]) {
    for field in fields {
        out.extend(field.to_le_bytes());
    }
}

pub(crate) fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend((bytes.len() as u64).to_le_bytes());
    out.extend(bytes);
}

/// In one write, so the reader wakes once.
pub(crate) fn write_frame(output: &mut impl Write, frame: &[u8]) -> io::Result<()> {
    let mut framed = Vec::with_capacity(8 + frame.len());
    put_bytes(&mut framed, frame);
    output.write_all(&framed)?;
    output.flush()
}

pub(crate) fn read_frame(input: &mut impl Read, max: u64) -> io::Result<Vec<u8>> {
    let mut len = [0; 8];
    input.read_exact(&mut len)?;
    let len = u64::from_le_bytes(len);
    if len > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("a frame of {len} bytes"),
        ));
    }
    let mut frame = vec![0; usize::try_from(len).map_err(io::Error::other)?];
    input.read_exact(&mut frame)?;
    Ok(frame)
}

fn corrupt(what: &str) -> Error {
    Error::Corrupt(format!("record: {what}"))
}

/// Reads fields off the front of a record. Running out of bytes is corruption.
pub(crate) struct Reader<'a>(pub(crate) &'a [u8]);

impl<'a> Reader<'a> {
    pub(crate) fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let (head, tail) = self
            .0
            .split_first_chunk()
            .ok_or_else(|| corrupt("truncated field"))?;
        self.0 = tail;
        Ok(*head)
    }

    pub(crate) fn byte(&mut self) -> Result<u8> {
        let [byte] = self.array()?;
        Ok(byte)
    }

    pub(crate) fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    pub(crate) fn u128(&mut self) -> Result<u128> {
        Ok(u128::from_le_bytes(self.array()?))
    }

    pub(crate) fn bytes(&mut self) -> Result<&'a [u8]> {
        let len = self.u64()?;
        let len = usize::try_from(len).map_err(|_| corrupt("oversized field"))?;
        let (head, tail) = self
            .0
            .split_at_checked(len)
            .ok_or_else(|| corrupt("truncated field"))?;
        self.0 = tail;
        Ok(head)
    }

    fn channel(&mut self, kind: u8) -> Result<ChannelRecord> {
        Ok(match kind {
            kind::OUTBOX => ChannelRecord::Outbox {
                to: self.partition()?,
                acked: self.u64()?,
            },
            kind::UNACKED => ChannelRecord::Unacked {
                tenant: match self.byte()? {
                    0 => None,
                    1 => Some(TenantId(self.u64()?)),
                    _ => return Err(corrupt("unknown credit")),
                },
                agent: AgentId(self.u64()?),
                letter: self.letter()?,
            },
            kind::CREDIT => ChannelRecord::Credit {
                to: self.partition()?,
                tenant: TenantId(self.u64()?),
                sent: self.u64()?,
                acked: self.u64()?,
                limit: self.u64()?,
            },
            kind::HELD => ChannelRecord::Held {
                tenant: TenantId(self.u64()?),
                agent: AgentId(self.u64()?),
                to_tenant: TenantId(self.u64()?),
                letter: self.letter()?,
            },
            kind::INBOX => ChannelRecord::Inbox {
                from: self.partition()?,
                last: self.u64()?,
            },
            _ => return Err(corrupt("unknown channel record")),
        })
    }

    pub(crate) fn partition(&mut self) -> Result<Partition> {
        Ok(Partition {
            depth: self.byte()?,
            prefix: self.u64()?,
        })
    }

    pub(crate) fn rooms(&mut self) -> Result<Vec<(TenantId, u64)>> {
        (0..self.u64()?)
            .map(|_| Ok((TenantId(self.u64()?), self.u64()?)))
            .collect()
    }

    pub(crate) fn event(&mut self) -> Result<Event> {
        Ok(match self.byte()? {
            0 => Event::Message(self.bytes()?.to_vec()),
            1 => Event::Bounced {
                handle: Handle(self.u64()?),
                message: self.bytes()?.to_vec(),
            },
            _ => return Err(corrupt("unknown event kind")),
        })
    }

    pub(crate) fn letter(&mut self) -> Result<Letter> {
        Ok(match self.byte()? {
            0 => Letter::Sent {
                sender: AgentId(self.u64()?),
                handle: Handle(self.u64()?),
                message: self.bytes()?.to_vec(),
            },
            1 => Letter::Bounced {
                handle: Handle(self.u64()?),
                message: self.bytes()?.to_vec(),
            },
            _ => return Err(corrupt("unknown letter kind")),
        })
    }

    pub(crate) fn string(&mut self) -> Result<String> {
        String::from_utf8(self.bytes()?.to_vec())
            .map_err(|_| corrupt("a key or value is not UTF-8"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn historical_steps_remain_readable_beyond_the_worker_output_limit() {
        let mut bytes = Vec::new();
        encode_inputs(&mut bytes, None, 0, [0; 32]);
        let start = bytes.len();
        let outputs = vec![
            Output::Put {
                key: "k".into(),
                value: "v".into()
            };
            crate::agent::MAX_OUTPUTS + 1
        ];
        encode_outcome(&mut bytes, Status::Done, &outputs);
        assert!(decode_outcome(Reader(&bytes[start..])).is_err());
        assert_eq!(decode_step(Reader(&bytes)).unwrap().outputs, outputs);
    }

    fn sample() -> Vec<Record> {
        let waiting = Step {
            result: None,
            time: 1_700_000_000_000_000_000,
            seed: [7; 32],
            status: Status::Waiting,
            outputs: vec![Output::Call(b"amount".to_vec())],
        };
        let done = Step {
            result: Some(b"1".to_vec()),
            time: 1_700_000_000_500_000_000,
            seed: [9; 32],
            status: Status::Done,
            outputs: vec![
                Output::Put {
                    key: "count".into(),
                    value: "1".into(),
                },
                Output::Send {
                    to: Handle(7),
                    message: b"counted".to_vec(),
                },
            ],
        };
        let elsewhere = Partition::of(AgentId(3), 2);
        let mut records = vec![
            Record::Agent(
                AgentId(1),
                AgentRecord::Event(Event::Message(b"increment".to_vec())),
            ),
            Record::Agent(
                AgentId(2),
                AgentRecord::Event(Event::Bounced {
                    handle: Handle(7),
                    message: b"counted".to_vec(),
                }),
            ),
            Record::Agent(AgentId(1), AgentRecord::Step(waiting)),
            Record::Agent(
                AgentId(2),
                AgentRecord::Grant {
                    handle: Handle(7),
                    target: AgentId(1),
                    tenant: TenantId(1),
                },
            ),
            Record::Agent(AgentId(2), AgentRecord::Step(done.clone())),
            Record::Agent(AgentId(2), AgentRecord::Rejected(done)),
            Record::Sent {
                sender: AgentId(2),
                tenant: TenantId(1),
                handle: Handle(8),
                to: AgentId(3),
                to_tenant: TenantId(2),
                message: b"increment".to_vec(),
            },
            Record::Received {
                from: elsewhere,
                seq: 4,
                agent: AgentId(1),
                event: Event::Message(b"increment".to_vec()),
            },
            Record::Refused {
                from: elsewhere,
                seq: 5,
                sender: AgentId(3),
                handle: Handle(9),
                message: b"increment".to_vec(),
            },
            Record::Acked {
                to: elsewhere,
                through: 5,
                rooms: vec![(TenantId(1), 7), (TenantId(2), 0)],
            },
            Record::Input {
                request: RequestId(u128::MAX - 1),
                agent: AgentId(1),
                event: b"increment".to_vec(),
            },
        ];
        records.extend(snapshot_sample(elsewhere));
        records
    }

    /// Records found only in snapshots.
    fn snapshot_sample(elsewhere: Partition) -> Vec<Record> {
        vec![
            Record::Agent(
                AgentId(1),
                AgentRecord::State(State::from([("count".into(), "1".into())])),
            ),
            Record::Request {
                request: RequestId(u128::MAX - 1),
                digest: [7; 32],
                handle: Some(Handle(17)),
            },
            Record::Binding(AgentId(1), TenantId(2), [4; 32]),
            Record::Agent(AgentId(1), AgentRecord::Uncertain),
            Record::Agent(AgentId(1), AgentRecord::Response(b"done".to_vec())),
            Record::Channel(ChannelRecord::Outbox {
                to: elsewhere,
                acked: 5,
            }),
            Record::Channel(ChannelRecord::Unacked {
                tenant: Some(TenantId(2)),
                agent: AgentId(3),
                letter: Letter::Sent {
                    sender: AgentId(2),
                    handle: Handle(8),
                    message: b"increment".to_vec(),
                },
            }),
            Record::Channel(ChannelRecord::Unacked {
                tenant: None,
                agent: AgentId(3),
                letter: Letter::Bounced {
                    handle: Handle(9),
                    message: b"increment".to_vec(),
                },
            }),
            Record::Channel(ChannelRecord::Credit {
                to: elsewhere,
                tenant: TenantId(2),
                sent: 300,
                acked: 100,
                limit: 200,
            }),
            Record::Channel(ChannelRecord::Held {
                tenant: TenantId(1),
                agent: AgentId(3),
                to_tenant: TenantId(2),
                letter: Letter::Sent {
                    sender: AgentId(2),
                    handle: Handle(8),
                    message: b"later".to_vec(),
                },
            }),
            Record::Channel(ChannelRecord::Inbox {
                from: elsewhere,
                last: 4,
            }),
        ]
    }

    fn encode(records: &[Record]) -> Vec<u8> {
        let mut batch = Batch::default();
        for record in records {
            match record {
                Record::Agent(agent, record) => batch.append_agent(*agent, record),
                Record::Binding(agent, tenant, revision) => {
                    batch.append_binding(*agent, *tenant, *revision);
                }
                Record::Sent {
                    sender,
                    tenant,
                    handle,
                    to,
                    to_tenant,
                    message,
                } => batch.append_sent((*sender, *tenant), *handle, (*to, *to_tenant), message),
                Record::Received {
                    from,
                    seq,
                    agent,
                    event,
                } => batch.append_received(*from, *seq, *agent, event),
                Record::Refused {
                    from,
                    seq,
                    sender,
                    handle,
                    message,
                } => batch.append_refused(*from, *seq, *sender, *handle, message),
                Record::Acked { to, through, rooms } => batch.append_acked(*to, *through, rooms),
                Record::Input {
                    request,
                    agent,
                    event,
                } => batch.append_input(*request, *agent, event),
                Record::Request {
                    request,
                    digest,
                    handle,
                } => batch.append_request(*request, *digest, *handle),
                Record::Channel(channel) => batch.append_channel(channel),
            }
        }
        batch.into_bytes()
    }

    #[test]
    fn records_decode_as_they_were_encoded() {
        assert_eq!(decode(&encode(&sample())).unwrap(), sample());
    }

    /// Journals on disk hold these bytes, so a change here needs a new format version.
    #[test]
    fn the_encoding_never_changes() {
        let bytes = encode(&sample());
        assert_eq!(
            (bytes.len(), crc32fast::hash(&bytes)),
            (1190, 3_680_759_788)
        );
    }

    #[test]
    fn a_truncated_record_is_corrupt() {
        let bytes = encode(&sample());
        let result = decode(&bytes[..bytes.len() - 1]);
        assert!(matches!(result, Err(Error::Corrupt(_))));
    }
}
