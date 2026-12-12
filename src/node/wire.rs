//! What nodes and clients send each other, one frame each: a kind byte, then its body.

use prost::Message as _;
use raft::eraftpb::Message;

use crate::agent::{AgentId, Handle, State, TenantId};
use crate::partition::{Mail, Partition};
use crate::record::{Reader, RequestId, put_bytes, put_letter, put_partition, put_rooms};
use crate::{Error, Result};

/// From a peer, which expects no reply, or from a client, which does.
#[derive(Debug, Clone)]
pub enum Request {
    /// For this node's replica of a partition.
    Raft(Partition, Box<Message>),
    Mail(Mail),
    /// See [`Client::send`](super::Client::send).
    Send {
        request: RequestId,
        agent: AgentId,
        event: Vec<u8>,
    },
    /// A single attempt without a request id. Use [`Request::GrantOnce`] for retries.
    Grant {
        holder: AgentId,
        target: AgentId,
    },
    /// See [`Client::grant_once`](super::Client::grant_once).
    GrantOnce {
        request: RequestId,
        holder: AgentId,
        target: AgentId,
    },
    /// See [`Client::state`](super::Client::state).
    State(AgentId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    Done,
    Granted(Handle),
    State(State),
    /// Ask the leader, if this node knows it.
    NotLeader(Option<u64>),
    Failed(String),
    /// The node lost the lead before the input committed. Send it again, under the same request id.
    Unknown,
    /// See [`Error::Busy`](crate::Error::Busy).
    Busy,
}

impl Request {
    /// Reject peer-only frames from clients before decoding Raft or mail payloads.
    pub(super) fn client_frame(frame: &[u8]) -> bool {
        matches!(frame.first(), Some(3 | 4 | 5 | 7))
    }

    pub(super) fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Self::Raft(partition, message) => {
                out.push(0);
                put_partition(&mut out, *partition);
                out.extend(message.encode_to_vec());
            }
            Self::Mail(Mail::Message {
                from,
                to,
                seq,
                agent,
                letter,
            }) => {
                out.push(1);
                put_partition(&mut out, *from);
                put_partition(&mut out, *to);
                out.extend(seq.to_le_bytes());
                out.extend(agent.0.to_le_bytes());
                put_letter(&mut out, letter);
            }
            Self::Mail(Mail::Ack {
                from,
                to,
                through,
                rooms,
            }) => {
                out.push(2);
                put_partition(&mut out, *from);
                put_partition(&mut out, *to);
                out.extend(through.to_le_bytes());
                put_rooms(&mut out, rooms);
            }
            Self::Mail(Mail::Blocked { from, to, tenants }) => {
                out.push(6);
                put_partition(&mut out, *from);
                put_partition(&mut out, *to);
                out.extend((tenants.len() as u64).to_le_bytes());
                for tenant in tenants {
                    out.extend(tenant.0.to_le_bytes());
                }
            }
            Self::Send {
                request,
                agent,
                event,
            } => {
                out.push(3);
                out.extend(request.0.to_le_bytes());
                out.extend(agent.0.to_le_bytes());
                put_bytes(&mut out, event);
            }
            Self::Grant { holder, target } => {
                out.push(4);
                out.extend(holder.0.to_le_bytes());
                out.extend(target.0.to_le_bytes());
            }
            Self::GrantOnce {
                request,
                holder,
                target,
            } => {
                out.push(7);
                out.extend(request.0.to_le_bytes());
                out.extend(holder.0.to_le_bytes());
                out.extend(target.0.to_le_bytes());
            }
            Self::State(agent) => {
                out.push(5);
                out.extend(agent.0.to_le_bytes());
            }
        }
        out
    }

    pub(super) fn decode(frame: &[u8]) -> Result<Self> {
        let mut frame = Reader(frame);
        Ok(match frame.byte()? {
            0 => Self::Raft(
                frame.partition()?,
                Box::new(Message::decode(frame.0).map_err(|_| corrupt("raft message"))?),
            ),
            1 => Self::Mail(Mail::Message {
                from: frame.partition()?,
                to: frame.partition()?,
                seq: frame.u64()?,
                agent: AgentId(frame.u64()?),
                letter: frame.letter()?,
            }),
            2 => Self::Mail(Mail::Ack {
                from: frame.partition()?,
                to: frame.partition()?,
                through: frame.u64()?,
                rooms: frame.rooms()?,
            }),
            3 => Self::Send {
                request: RequestId(u128::from_le_bytes(frame.array()?)),
                agent: AgentId(frame.u64()?),
                event: frame.bytes()?.to_vec(),
            },
            4 => Self::Grant {
                holder: AgentId(frame.u64()?),
                target: AgentId(frame.u64()?),
            },
            5 => Self::State(AgentId(frame.u64()?)),
            6 => Self::Mail(Mail::Blocked {
                from: frame.partition()?,
                to: frame.partition()?,
                tenants: (0..frame.u64()?)
                    .map(|_| Ok(TenantId(frame.u64()?)))
                    .collect::<Result<_>>()?,
            }),
            7 => Self::GrantOnce {
                request: RequestId(u128::from_le_bytes(frame.array()?)),
                holder: AgentId(frame.u64()?),
                target: AgentId(frame.u64()?),
            },
            _ => return Err(corrupt("request kind")),
        })
    }
}

impl Reply {
    pub(super) fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Self::Done => out.push(0),
            Self::Granted(handle) => {
                out.push(1);
                out.extend(handle.0.to_le_bytes());
            }
            Self::State(state) => {
                out.push(2);
                for (key, value) in state {
                    put_bytes(&mut out, key.as_bytes());
                    put_bytes(&mut out, value.as_bytes());
                }
            }
            Self::NotLeader(leader) => {
                out.push(3);
                out.extend(leader.unwrap_or(raft::INVALID_ID).to_le_bytes());
            }
            Self::Failed(message) => {
                out.push(4);
                out.extend(message.as_bytes());
            }
            Self::Unknown => out.push(5),
            Self::Busy => out.push(6),
        }
        out
    }

    pub(super) fn decode(frame: &[u8]) -> Result<Self> {
        let mut frame = Reader(frame);
        Ok(match frame.byte()? {
            0 => Self::Done,
            1 => Self::Granted(Handle(frame.u64()?)),
            2 => {
                let mut state = State::new();
                while !frame.0.is_empty() {
                    state.insert(frame.string()?, frame.string()?);
                }
                Self::State(state)
            }
            3 => {
                let leader = frame.u64()?;
                Self::NotLeader((leader != raft::INVALID_ID).then_some(leader))
            }
            4 => Self::Failed(String::from_utf8_lossy(frame.0).into_owned()),
            5 => Self::Unknown,
            6 => Self::Busy,
            _ => return Err(corrupt("reply kind")),
        })
    }
}

fn corrupt(what: &str) -> Error {
    Error::Corrupt(format!("frame: {what}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::partition::Letter;

    #[test]
    fn acknowledgements_and_probes_decode_as_they_were_encoded() {
        let from = Partition::of(AgentId(1), 1);
        let to = Partition::of(AgentId(3), 1);
        let ack = Mail::Ack {
            from,
            to,
            through: 4,
            rooms: vec![(TenantId(1), 7), (TenantId(2), 0)],
        };
        let blocked = Mail::Blocked {
            from,
            to,
            tenants: vec![TenantId(1), TenantId(2)],
        };
        for mail in [ack, blocked] {
            let frame = Request::Mail(mail.clone()).encode();
            let decoded = Request::decode(&frame).unwrap();
            assert!(matches!(decoded, Request::Mail(decoded) if decoded == mail));
        }
    }

    #[test]
    fn letters_decode_as_they_were_encoded() {
        let sent = Letter::Sent {
            sender: AgentId(1),
            handle: Handle(2),
            message: b"increment".to_vec(),
        };
        let bounced = Letter::Bounced {
            handle: Handle(2),
            message: b"increment".to_vec(),
        };
        for letter in [sent, bounced] {
            let mail = Mail::Message {
                from: Partition::of(AgentId(1), 1),
                to: Partition::of(AgentId(3), 1),
                seq: 4,
                agent: AgentId(3),
                letter,
            };
            let frame = Request::Mail(mail.clone()).encode();
            let decoded = Request::decode(&frame).unwrap();
            assert!(matches!(decoded, Request::Mail(decoded) if decoded == mail));
        }
    }
}
