//! Reading back the records of an entry or snapshot.

use super::fields::{corrupt, decode_ran};
use super::{AgentRecord, ChannelRecord, Reader, Record, RequestId, Settled, decode_step, kind};
use crate::Result;
use crate::agent::{AgentId, Handle, Response, State, TenantId};

pub(crate) fn decode(bytes: &[u8]) -> Result<Vec<Record>> {
    let mut entry = Reader(bytes);
    let mut records = Vec::new();
    while !entry.0.is_empty() {
        let mut record = Reader(entry.bytes()?);
        records.push(match record.byte()? {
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
            kind => Record::Agent(AgentId(record.u64()?), record.agent(kind)?),
        });
    }
    Ok(records)
}

impl Reader<'_> {
    /// The rest of a record of one agent's.
    fn agent(mut self, kind: u8) -> Result<AgentRecord> {
        Ok(match kind {
            kind::EVENT => AgentRecord::Event(self.event()?),
            kind::STEP => AgentRecord::Step(decode_step(self)?),
            kind::GRANT => AgentRecord::Grant {
                handle: Handle(self.u64()?),
                target: AgentId(self.u64()?),
                tenant: TenantId(self.u64()?),
            },
            kind::STATE => {
                let mut state = State::new();
                while !self.0.is_empty() {
                    state.insert(self.string()?, self.string()?);
                }
                AgentRecord::State(state)
            }
            kind::ANSWER => AgentRecord::Response(Response::Answer(self.bytes()?.to_vec())),
            kind::FAILED => AgentRecord::Response(Response::Failed(self.string()?)),
            kind::UNCERTAIN => AgentRecord::Uncertain,
            kind::SETTLED => AgentRecord::Settled(Settled {
                time: i64::from_le_bytes(self.array()?),
                response: self.response()?,
                by: if self.0.is_empty() {
                    None
                } else {
                    Some(self.u64()?)
                },
            }),
            kind::OLD_REJECTED => AgentRecord::Step(decode_step(self)?.refuse()),
            kind::RAN => AgentRecord::Ran(decode_ran(self)?),
            kind::REJECTED => AgentRecord::Rejected(decode_ran(self)?),
            _ => return Err(corrupt("unknown record kind")),
        })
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
}
