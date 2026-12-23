//! Calls to once endpoints, whose providers would act on a repeat (see
//! [`Gateways::add_once_endpoints`](crate::Gateways::add_once_endpoints)).
//!
//! The leader sends such a call only after the log has taken its claim on it (see
//! [`Runtime::claim_call`](crate::Runtime::claim_call)), so no node sends it again. If another node leads by the time it is
//! answered, this one passes the answer on, as often as it takes. If the answer is lost, the call is
//! held until an operator settles it.

use std::collections::{BTreeMap, HashMap};
use std::mem;

use super::replies::MAX_READ_BYTES;
use super::{Node, RESEND, Reply, Request};
use crate::agent::{AgentId, Call, CallId, Response, TenantId};
use crate::gateway::{CALL_TIME, GRACE};
use crate::partition::Partition;
use crate::record::{Reader, put_bytes, put_u64s};
use crate::{Error, Result};

/// How many ticks after a leader loses the lead a call that it claimed may still be out: as long as
/// a gateway may take, at ten ticks a second.
const MAX_OUT: u64 = 10 * (CALL_TIME.as_secs() + GRACE.as_secs());
/// The bytes of requests in one [`Reply::Calls`], unless the first is larger.
const PAGE: usize = 1 << 20;
/// The largest [`Reply::Calls`]: a page, or one call with the largest request.
const MAX_PAGE: usize = 9 << 20;
/// The bytes of answers passed on at a time, unless the first is larger. Raft shares the connection.
const MAX_PASSED_ON: usize = 4 << 20;

/// A call to a once endpoint that has no answer yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedCall {
    pub call: Call,
    /// When the agent made it, in nanoseconds since the Unix epoch.
    pub made: i64,
    /// Whether the answer is lost, so that the agent waits until an operator settles the call (see
    /// [`Client::settle`](crate::Client::settle)). Otherwise a node may still be making it.
    pub held: bool,
}

impl ClaimedCall {
    pub(super) fn encode(&self, out: &mut Vec<u8>) {
        put_u64s(out, [self.call.agent.0, self.call.tenant.0]);
        out.extend(self.call.id.0.to_le_bytes());
        put_bytes(out, &self.call.request);
        out.extend(self.made.to_le_bytes());
        out.push(self.held.into());
    }

    pub(super) fn decode(frame: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            call: Call {
                agent: AgentId(frame.u64()?),
                tenant: TenantId(frame.u64()?),
                id: CallId(frame.u128()?),
                request: frame.bytes()?.to_vec(),
            },
            made: i64::from_le_bytes(frame.array()?),
            held: frame.byte()? != 0,
        })
    }
}

#[derive(Default)]
pub(super) struct Claims {
    /// What the log has yet to take, by receipt token.
    proposed: BTreeMap<u64, Proposed>,
    /// Calls whose claims the log has taken, or that may be another node's to make.
    decided: Vec<(Call, bool)>,
    /// Answers that another leader has to take.
    undelivered: Vec<(Call, Response)>,
    /// The calls this node has claimed that still wait, each with its agent and whether its answer is
    /// lost.
    made: HashMap<CallId, (AgentId, bool)>,
    /// The term in which this node leads each partition, and its first tick.
    leads: BTreeMap<Partition, (u64, u64)>,
}

enum Proposed {
    Claim(Call),
    Answer(Call, Response),
}

impl Claims {
    /// Calls whose claims have yet to commit.
    pub(super) fn proposed(&self) -> impl Iterator<Item = &Call> {
        self.proposed
            .values()
            .filter_map(|proposed| match proposed {
                Proposed::Claim(call) => Some(call),
                Proposed::Answer(..) => None,
            })
    }

    pub(super) fn undelivered(&self) -> &[(Call, Response)] {
        &self.undelivered
    }

    /// Calls whose claims have been decided since the last time, and whether to make each.
    pub(super) fn take_decided(&mut self) -> Vec<(Call, bool)> {
        mem::take(&mut self.decided)
    }

    /// Takes what became of what was proposed with `token`, if it was a claim or an answer.
    pub(super) fn decide(&mut self, token: u64, committed: bool) {
        match self.proposed.remove(&token) {
            Some(Proposed::Claim(call)) => {
                if !committed {
                    self.made.remove(&call.id);
                }
                self.decided.push((call, committed));
            }
            Some(Proposed::Answer(call, response)) => {
                if committed {
                    self.made.remove(&call.id);
                } else {
                    self.made.insert(call.id, (call.agent, false));
                    self.undelivered.push((call, response));
                }
            }
            None => {}
        }
    }
}

impl Node {
    /// Claims `call`, for this node to make once [`Claims::take_decided`] says so.
    pub(super) fn claim(&mut self, call: Call) -> Result<()> {
        self.tokens += 1;
        let token = self.tokens;
        self.runtime(call.agent).claim_call(&call, token)?;
        self.claims.made.insert(call.id, (call.agent, false));
        self.claims.proposed.insert(token, Proposed::Claim(call));
        Ok(())
    }

    /// Notes that nobody will hear what came of a claimed `call`.
    pub(super) fn lose(&mut self, call: &Call) {
        self.previews.remove(call.id);
        if let Some((_, lost)) = self.claims.made.get_mut(&call.id) {
            *lost = true;
        }
    }

    /// Gives `call`'s agent what came of it. Returns both if the partition has no room for it yet.
    /// A late or repeated answer is dropped, and so is one for another leader unless this node
    /// claimed the call, since that leader makes any other call again.
    pub(super) fn answer(
        &mut self,
        call: Call,
        response: Response,
    ) -> Result<Option<(Call, Response)>> {
        self.check_running()?;
        let claimed = self.claims.made.contains_key(&call.id);
        let runtime = self.runtime(call.agent);
        let taken = match &response {
            Response::Answer(result) => runtime.resume(&call, result),
            Response::Failed(reason) => runtime.fail(&call, reason),
        };
        if matches!(taken, Err(Error::Busy)) {
            return Ok(Some((call, response)));
        }
        let waits = runtime.is_claimed(call.agent, call.id);
        self.previews.remove(call.id);
        match taken {
            Ok(()) if claimed => {
                self.tokens += 1;
                let token = self.tokens;
                self.runtime(call.agent).receipt(token);
                let answer = Proposed::Answer(call, response);
                self.claims.proposed.insert(token, answer);
            }
            Err(Error::NotServing) if claimed && waits => {
                self.claims.undelivered.push((call, response));
            }
            Ok(()) | Err(Error::NotServing | Error::NotWaiting { .. }) => {}
            Err(err) => return Err(err),
        }
        Ok(None)
    }

    /// Follows who leads, and passes answers on.
    pub(super) fn tick_claims(&mut self) -> Result<()> {
        for (&partition, runtime) in &self.partitions {
            if runtime.is_serving() {
                let lead = self.claims.leads.entry(partition).or_default();
                if lead.0 != runtime.term() {
                    *lead = (runtime.term(), self.ticks);
                }
            }
        }
        if !self.ticks.is_multiple_of(RESEND) {
            return Ok(());
        }
        let (partitions, depth) = (&self.partitions, self.cluster.depth);
        self.claims.made.retain(|&call, &mut (agent, _)| {
            partitions[&Partition::of(agent, depth)].is_claimed(agent, call)
        });
        for (call, response) in mem::take(&mut self.claims.undelivered) {
            // This node may lead again.
            let busy = self.answer(call, response)?;
            self.claims.undelivered.extend(busy);
        }
        let mut passed_on = 0;
        for (call, response) in &self.claims.undelivered {
            let partition = Partition::of(call.agent, depth);
            if let Some(leader) = self.partitions[&partition].leader()
                && leader != self.id
                && (passed_on == 0 || passed_on + response.len() <= MAX_PASSED_ON)
            {
                passed_on += response.len();
                let answered = Request::Answered {
                    agent: call.agent,
                    call: call.id,
                    response: response.clone(),
                };
                self.messages.push((leader, answered));
            }
        }
        Ok(())
    }

    /// Takes the answer that another node had to a call it claimed. That node sends it again until
    /// the log has it.
    pub(super) fn take_answer(&mut self, agent: AgentId, id: CallId, response: &Response) {
        let runtime = self.runtime(agent);
        if let Some(tenant) = runtime.tenant(agent) {
            let call = Call {
                agent,
                tenant,
                id,
                request: Vec::new(),
            };
            let _ = match response {
                Response::Answer(result) => runtime.resume(&call, result),
                Response::Failed(reason) => runtime.fail(&call, reason),
            };
        }
    }

    /// A page of the claimed calls of agents from `from` on. Without asking a quorum: an operator
    /// who settles one that is no longer held is refused.
    pub(super) fn list_calls(
        &mut self,
        partition: Partition,
        from: AgentId,
        tenant: Option<TenantId>,
    ) -> Result<Reply> {
        if self.read_bytes > MAX_READ_BYTES - MAX_PAGE {
            return Err(Error::Busy);
        }
        let runtime = self.partitions.get(&partition);
        let runtime = runtime.ok_or(Error::WrongPartition)?;
        let calls = runtime.claimed_calls(from, tenant, PAGE)?;
        let calls = calls.into_iter().map(|(call, made)| {
            self.read_bytes += call.request.len();
            ClaimedCall {
                held: self.is_held(partition, call.id),
                call,
                made,
            }
        });
        Ok(Reply::Calls(calls.collect()))
    }

    /// Gives agent `agent` what operator `by` found out about its held `call`.
    pub(super) fn settle(
        &mut self,
        agent: AgentId,
        call: CallId,
        response: Response,
        by: Option<u64>,
    ) -> Result<()> {
        let partition = Partition::of(agent, self.cluster.depth);
        let runtime = &self.partitions[&partition];
        if runtime.is_serving() && runtime.is_claimed(agent, call) && !self.is_held(partition, call)
        {
            return Err(Error::Refused("a node may still be making the call".into()));
        }
        self.runtime(agent).settle_call(agent, call, response, by)
    }

    /// Whether nobody is making the claimed `call` any more. This leader knows of those it claimed,
    /// and of another's only once it must have ended.
    fn is_held(&self, partition: Partition, call: CallId) -> bool {
        match self.claims.made.get(&call) {
            Some(&(_, lost)) => lost,
            None => self
                .claims
                .leads
                .get(&partition)
                .is_some_and(|&(term, since)| {
                    term == self.partitions[&partition].term() && self.ticks - since >= MAX_OUT
                }),
        }
    }
}

#[cfg(test)]
mod tests;
