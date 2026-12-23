//! Replies to clients: what each waits for, and when it goes out.
//!
//! A client hears that its input was taken only once it has committed (see [`Runtime::receipt`]).
//! A state request waits until a quorum confirms the leader and that leader has applied the
//! committed log through the read index. Reads in one batch share a round of heartbeats.

use std::collections::{BTreeSet, VecDeque};

use super::{Node, Reply};
use crate::agent::{self, AgentId};
use crate::partition::Partition;
use crate::runtime::{Receipt, Runtime};
use crate::{Error, Result};

/// Maximum pending reads on an isolated partition.
const MAX_READS: usize = 1_024;
/// Reserve enough headroom for a single largest state before reading it.
pub(super) const MAX_READ_BYTES: usize = 64 << 20;
/// Bound even repeated retries that consume no new event bytes.
pub(super) const MAX_RECEIPTS: usize = 4_096;

#[derive(Default)]
pub(super) struct Reads {
    queue: VecDeque<Read>,
    /// The last token for which we have sent a quorum request.
    sent: u64,
}

struct Read {
    connection: u64,
    agent: AgentId,
    token: u64,
    term: u64,
}

impl Reads {
    /// Has a quorum confirm the leader for the reads that came since the last time.
    pub(super) fn confirm(&mut self, runtime: &mut Runtime) {
        if let Some(last) = self.queue.back()
            && last.term == runtime.term()
            && last.token > self.sent
        {
            runtime.read_index(last.token);
            self.sent = last.token;
        }
    }
}

impl Node {
    pub(super) fn read_state(&mut self, connection: u64, agent: AgentId) {
        let partition = Partition::of(agent, self.cluster.depth);
        let runtime = &self.partitions[&partition];
        let reads = self.reads.entry(partition).or_default();
        if !runtime.is_serving() {
            self.replies
                .push((connection, Reply::NotLeader(runtime.leader())));
        } else if reads.queue.len() >= MAX_READS {
            self.replies.push((connection, Reply::Busy));
        } else {
            self.tokens += 1;
            reads.queue.push_back(Read {
                agent,
                connection,
                token: self.tokens,
                term: runtime.term(),
            });
        }
    }

    pub(super) fn reply_once_committed(
        &mut self,
        connection: u64,
        agent: AgentId,
        taken: Result<Reply>,
    ) {
        match taken {
            Ok(reply) => {
                self.tokens += 1;
                let token = self.tokens;
                if let Some(timing) = &mut self.timing {
                    timing.admit(token);
                }
                self.runtime(agent).receipt(token);
                self.held.insert(token, (connection, agent, reply));
            }
            Err(err) => {
                let partition = Partition::of(agent, self.cluster.depth);
                let reply = self.reply_or_refuse(partition, Err(err));
                self.replies.push((connection, reply));
            }
        }
    }

    pub(super) fn reply_or_refuse(&self, partition: Partition, answer: Result<Reply>) -> Reply {
        match answer {
            Ok(reply) => reply,
            Err(Error::NotServing) => Reply::NotLeader(self.partitions[&partition].leader()),
            Err(Error::Busy) => Reply::Busy,
            Err(Error::Refused(reason)) => Reply::Failed(reason),
            Err(err) => Reply::Failed(err.to_string()),
        }
    }

    /// A fresh send can share a sync with a fast step on the same agent.
    /// The agent may still be processing an older event in its inbox.
    pub(super) fn lone_input_since(&self, previous: u64) -> Option<AgentId> {
        if self.held.len() == 1
            && let Some((&token, (_, agent, Reply::Done))) = self.held.first_key_value()
            && token > previous
        {
            return Some(*agent);
        }
        None
    }

    /// Only receipts released by an applied commit or by loss of leadership.
    /// Requests held for a future commit stay in their runtime.
    pub(super) fn collect_receipts(&mut self) {
        for receipt in self
            .partitions
            .values_mut()
            .flat_map(Runtime::take_receipts)
        {
            let (token, committed) = match receipt {
                Receipt::Committed(token) => (token, true),
                Receipt::Unknown(token) => (token, false),
            };
            self.claims.decide(token, committed);
            if let Some((connection, _, reply)) = self.held.remove(&token) {
                if let Some(timing) = &mut self.timing {
                    timing.release(token, committed);
                }
                let reply = if committed { reply } else { Reply::Unknown };
                self.replies.push((connection, reply));
            }
        }
    }

    /// Answers the reads that a quorum has confirmed, and those that this node can't any more.
    pub(super) fn collect_reads(&mut self) {
        for (partition, reads) in &mut self.reads {
            let runtime = &self.partitions[partition];
            while let Some(read) = reads.queue.front() {
                let reply = if !runtime.is_serving() || runtime.term() != read.term {
                    Reply::NotLeader(runtime.leader())
                } else if read.token <= runtime.confirmed_read() {
                    if self.read_bytes > MAX_READ_BYTES - agent::MAX_STATE {
                        Reply::Busy
                    } else {
                        match runtime.state(read.agent) {
                            Ok(state) => {
                                self.read_bytes += state
                                    .iter()
                                    .map(|(k, v)| agent::pair_footprint(k, v))
                                    .sum::<usize>();
                                Reply::State(state)
                            }
                            Err(err) => Reply::Failed(err.to_string()),
                        }
                    }
                } else {
                    break;
                };
                self.replies.push((read.connection, reply));
                reads.queue.pop_front();
            }
        }
    }

    /// The connections with an answer to come.
    pub(super) fn waiting(&self) -> BTreeSet<u64> {
        let receipts = self.held.values().map(|(connection, ..)| *connection);
        let reads = self.reads.values().flat_map(|reads| &reads.queue);
        receipts.chain(reads.map(|read| read.connection)).collect()
    }
}
