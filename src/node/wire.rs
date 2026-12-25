//! What nodes and clients send each other, one frame each: a kind byte, then its body.

use prost::Message as _;
use raft::eraftpb::Message;

use super::ClaimedCall;
use crate::agent::{AgentId, CallId, Handle, Response, State, TenantId};
use crate::gateway::Preview;
use crate::partition::{Mail, Partition};
use crate::record::{
    Reader, RequestId, put_bytes, put_letter, put_partition, put_response, put_rooms,
};
use crate::{Error, Result};

/// The kind byte of a [`Request`].
mod request {
    pub(super) const RAFT: u8 = 0;
    pub(super) const MESSAGE: u8 = 1;
    pub(super) const ACK: u8 = 2;
    pub(super) const SEND: u8 = 3;
    pub(super) const GRANT: u8 = 4;
    pub(super) const STATE: u8 = 5;
    pub(super) const BLOCKED: u8 = 6;
    pub(super) const GRANT_ONCE: u8 = 7;
    pub(super) const PREVIEW: u8 = 8;
    pub(super) const ANSWERED: u8 = 9;
    pub(super) const CALLS: u8 = 10;
    pub(super) const SETTLE: u8 = 11;
}

/// The kind byte of a [`Reply`].
mod reply {
    pub(super) const DONE: u8 = 0;
    pub(super) const GRANTED: u8 = 1;
    pub(super) const STATE: u8 = 2;
    pub(super) const NOT_LEADER: u8 = 3;
    pub(super) const FAILED: u8 = 4;
    pub(super) const UNKNOWN: u8 = 5;
    pub(super) const BUSY: u8 = 6;
    pub(super) const PENDING: u8 = 7;
    pub(super) const PREVIEW: u8 = 8;
    pub(super) const CALLS: u8 = 9;
}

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
    /// See [`Client::preview`](super::Client::preview).
    Preview {
        agent: AgentId,
        stream: u64,
        from: u64,
    },
    /// What came of a call to a once endpoint, from the node that made it, which leads no more.
    Answered {
        agent: AgentId,
        call: CallId,
        response: Response,
    },
    /// See [`Client::calls`](super::Client::calls).
    Calls {
        partition: Partition,
        from: AgentId,
        /// The only tenant whose calls to list. A node takes it from the connection, not the
        /// request.
        tenant: Option<TenantId>,
    },
    /// See [`Client::settle`](super::Client::settle).
    Settle {
        agent: AgentId,
        call: CallId,
        response: Response,
        /// The operator who settles it. A node takes it from the connection, not the request.
        by: Option<u64>,
    },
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
    /// The answer is still to come. Only [`Node::serve`](super::Node::serve) says so, every half
    /// second, so that a client can tell a node that is slow from one that is gone, as with gRPC's
    /// keepalive.
    Pending,
    /// `None` if nothing has come of a reply that the agent waits for.
    Preview(Option<Preview>),
    /// By agent. Ask again from the agent after the last one until there are none.
    Calls(Vec<ClaimedCall>),
}

impl Request {
    /// Reject peer-only frames from clients before decoding Raft or mail payloads.
    pub(super) fn client_frame(frame: &[u8]) -> bool {
        matches!(
            frame.first(),
            Some(
                &(request::SEND
                    | request::GRANT
                    | request::STATE
                    | request::GRANT_ONCE
                    | request::PREVIEW
                    | request::CALLS
                    | request::SETTLE)
            )
        )
    }

    #[expect(clippy::too_many_lines, reason = "step 3 replaces this")]
    pub(super) fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Self::Raft(partition, message) => {
                out.push(request::RAFT);
                put_partition(&mut out, *partition);
                out.extend(message.encode_to_vec());
            }
            Self::Mail(mail) => put_mail(&mut out, mail),
            Self::Send {
                request,
                agent,
                event,
            } => {
                out.push(request::SEND);
                out.extend(request.0.to_le_bytes());
                out.extend(agent.0.to_le_bytes());
                put_bytes(&mut out, event);
            }
            Self::Grant { holder, target } => {
                out.push(request::GRANT);
                out.extend(holder.0.to_le_bytes());
                out.extend(target.0.to_le_bytes());
            }
            Self::GrantOnce {
                request,
                holder,
                target,
            } => {
                out.push(request::GRANT_ONCE);
                out.extend(request.0.to_le_bytes());
                out.extend(holder.0.to_le_bytes());
                out.extend(target.0.to_le_bytes());
            }
            Self::State(agent) => {
                out.push(request::STATE);
                out.extend(agent.0.to_le_bytes());
            }
            Self::Preview {
                agent,
                stream,
                from,
            } => {
                out.push(request::PREVIEW);
                for field in [agent.0, *stream, *from] {
                    out.extend(field.to_le_bytes());
                }
            }
            Self::Answered {
                agent,
                call,
                response,
            } => {
                out.push(request::ANSWERED);
                out.extend(agent.0.to_le_bytes());
                out.extend(call.0.to_le_bytes());
                put_response(&mut out, response);
            }
            Self::Calls {
                partition,
                from,
                tenant: _,
            } => {
                out.push(request::CALLS);
                put_partition(&mut out, *partition);
                out.extend(from.0.to_le_bytes());
            }
            Self::Settle {
                agent,
                call,
                response,
                by: _,
            } => {
                out.push(request::SETTLE);
                out.extend(agent.0.to_le_bytes());
                out.extend(call.0.to_le_bytes());
                put_response(&mut out, response);
            }
        }
        out
    }

    #[expect(clippy::too_many_lines, reason = "step 3 replaces this")]
    pub(super) fn decode(frame: &[u8]) -> Result<Self> {
        let mut frame = Reader(frame);
        Ok(match frame.byte()? {
            request::RAFT => Self::Raft(
                frame.partition()?,
                Box::new(Message::decode(frame.0).map_err(|_| corrupt("raft message"))?),
            ),
            request::MESSAGE => Self::Mail(Mail::Message {
                from: frame.partition()?,
                to: frame.partition()?,
                seq: frame.u64()?,
                agent: AgentId(frame.u64()?),
                letter: frame.letter()?,
            }),
            request::ACK => Self::Mail(Mail::Ack {
                from: frame.partition()?,
                to: frame.partition()?,
                through: frame.u64()?,
                rooms: frame.rooms()?,
            }),
            request::SEND => Self::Send {
                request: RequestId(u128::from_le_bytes(frame.array()?)),
                agent: AgentId(frame.u64()?),
                event: frame.bytes()?.to_vec(),
            },
            request::GRANT => Self::Grant {
                holder: AgentId(frame.u64()?),
                target: AgentId(frame.u64()?),
            },
            request::STATE => Self::State(AgentId(frame.u64()?)),
            request::BLOCKED => Self::Mail(Mail::Blocked {
                from: frame.partition()?,
                to: frame.partition()?,
                tenants: (0..frame.u64()?)
                    .map(|_| Ok(TenantId(frame.u64()?)))
                    .collect::<Result<_>>()?,
            }),
            request::GRANT_ONCE => Self::GrantOnce {
                request: RequestId(u128::from_le_bytes(frame.array()?)),
                holder: AgentId(frame.u64()?),
                target: AgentId(frame.u64()?),
            },
            request::PREVIEW => Self::Preview {
                agent: AgentId(frame.u64()?),
                stream: frame.u64()?,
                from: frame.u64()?,
            },
            request::ANSWERED => Self::Answered {
                agent: AgentId(frame.u64()?),
                call: CallId(frame.u128()?),
                response: frame.response()?,
            },
            request::CALLS => Self::Calls {
                partition: frame.partition()?,
                from: AgentId(frame.u64()?),
                tenant: None,
            },
            request::SETTLE => Self::Settle {
                agent: AgentId(frame.u64()?),
                call: CallId(frame.u128()?),
                response: frame.response()?,
                by: None,
            },
            _ => return Err(corrupt("request kind")),
        })
    }
}

impl Reply {
    pub(super) fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Self::Done => out.push(reply::DONE),
            Self::Granted(handle) => {
                out.push(reply::GRANTED);
                out.extend(handle.0.to_le_bytes());
            }
            Self::State(state) => {
                out.push(reply::STATE);
                for (key, value) in state {
                    put_bytes(&mut out, key.as_bytes());
                    put_bytes(&mut out, value.as_bytes());
                }
            }
            Self::NotLeader(leader) => {
                out.push(reply::NOT_LEADER);
                out.extend(leader.unwrap_or(raft::INVALID_ID).to_le_bytes());
            }
            Self::Failed(message) => {
                out.push(reply::FAILED);
                out.extend(message.as_bytes());
            }
            Self::Unknown => out.push(reply::UNKNOWN),
            Self::Busy => out.push(reply::BUSY),
            Self::Pending => out.push(reply::PENDING),
            Self::Preview(preview) => {
                out.push(reply::PREVIEW);
                if let Some(preview) = preview {
                    preview.encode(&mut out);
                }
            }
            Self::Calls(calls) => {
                out.push(reply::CALLS);
                for call in calls {
                    call.encode(&mut out);
                }
            }
        }
        out
    }

    pub(super) fn decode(frame: &[u8]) -> Result<Self> {
        let mut frame = Reader(frame);
        Ok(match frame.byte()? {
            reply::DONE => Self::Done,
            reply::GRANTED => Self::Granted(Handle(frame.u64()?)),
            reply::STATE => {
                let mut state = State::new();
                while !frame.0.is_empty() {
                    state.insert(frame.string()?, frame.string()?);
                }
                Self::State(state)
            }
            reply::NOT_LEADER => {
                let leader = frame.u64()?;
                Self::NotLeader((leader != raft::INVALID_ID).then_some(leader))
            }
            reply::FAILED => Self::Failed(String::from_utf8_lossy(frame.0).into_owned()),
            reply::UNKNOWN => Self::Unknown,
            reply::BUSY => Self::Busy,
            reply::PENDING => Self::Pending,
            reply::PREVIEW if frame.0.is_empty() => Self::Preview(None),
            reply::PREVIEW => Self::Preview(Some(Preview::decode(&mut frame)?)),
            reply::CALLS => {
                let mut calls = Vec::new();
                while !frame.0.is_empty() {
                    calls.push(ClaimedCall::decode(&mut frame)?);
                }
                Self::Calls(calls)
            }
            _ => return Err(corrupt("reply kind")),
        })
    }
}

/// A mail's kind byte, then its body.
fn put_mail(out: &mut Vec<u8>, mail: &Mail) {
    match mail {
        Mail::Message {
            from,
            to,
            seq,
            agent,
            letter,
        } => {
            out.push(request::MESSAGE);
            put_partition(out, *from);
            put_partition(out, *to);
            out.extend(seq.to_le_bytes());
            out.extend(agent.0.to_le_bytes());
            put_letter(out, letter);
        }
        Mail::Ack {
            from,
            to,
            through,
            rooms,
        } => {
            out.push(request::ACK);
            put_partition(out, *from);
            put_partition(out, *to);
            out.extend(through.to_le_bytes());
            put_rooms(out, rooms);
        }
        Mail::Blocked { from, to, tenants } => {
            out.push(request::BLOCKED);
            put_partition(out, *from);
            put_partition(out, *to);
            out.extend((tenants.len() as u64).to_le_bytes());
            for tenant in tenants {
                out.extend(tenant.0.to_le_bytes());
            }
        }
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
