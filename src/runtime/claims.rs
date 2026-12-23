//! Calls that must go out at most once, since their provider would act on a repeat.
//!
//! The log takes a claim before the call goes out, and no leader releases a claimed call again. It
//! waits for its answer or, if that is lost, for an operator to find out what happened and settle
//! it.

use super::{MAX_REASON, MAX_RESULT, MAX_RESULTS, Runtime};
use crate::agent::{self, Agent, AgentId, Call, CallId, Response, TenantId, envelope};
use crate::record::{AgentRecord, Settled};
use crate::{Error, Result};

impl Runtime {
    /// Reserve one attempt for a trusted host whose provider cannot deduplicate.
    /// Use a fresh receipt token. Propose the claim and submit the call only after
    /// [`Receipt::Committed`](super::Receipt::Committed) for that token. Never submit on
    /// [`Receipt::Unknown`](super::Receipt::Unknown). A committed claim survives failover as an
    /// uncertain call until a verified result arrives, even if the host crashed before sending
    /// anything.
    pub fn claim_call(&mut self, call: &Call, token: u64) -> Result<()> {
        self.check_serving()?;
        if self.agents.get(&call.agent).is_some_and(Agent::uncertain) {
            return Err(Error::NotWaiting {
                agent: call.agent,
                call: call.id,
            });
        }
        self.mark_uncertain(call)?;
        self.receipt(token);
        Ok(())
    }

    /// Pauses reissue of a call whose outcome is unknown. Propose the change before relying
    /// on it. A crash before commitment still requires downstream idempotency.
    pub fn mark_uncertain(&mut self, call: &Call) -> Result<()> {
        self.check_serving()?;
        self.split_entry();
        let agent = self
            .agents
            .get_mut(&call.agent)
            .ok_or(Error::NoAgent(call.agent))?;
        if agent.pending_call().as_ref() != Some(call) {
            return Err(Error::NotWaiting {
                agent: call.agent,
                call: call.id,
            });
        }
        if !agent.uncertain() {
            self.batch.append_uncertain(call.agent);
            agent.mark_uncertain();
        }
        Ok(())
    }

    /// On the leader, inspect the call awaiting reconciliation. After checking the provider
    /// by call ID, pass its confirmed result to [`Runtime::resume`], or what went wrong to
    /// [`Runtime::fail`], and propose it.
    pub fn uncertain_call(&self, id: AgentId) -> Result<Option<Call>> {
        self.check_serving()?;
        let agent = self.agents.get(&id).ok_or(Error::NoAgent(id))?;
        Ok(if agent.uncertain() {
            agent.pending_call()
        } else {
            None
        })
    }

    /// The claimed calls of agents from `from` on, by agent, each with when its agent made it. Only
    /// `tenant`'s, if there is one. The first, and as many more as take `bytes` together.
    pub(crate) fn claimed_calls(
        &self,
        from: AgentId,
        tenant: Option<TenantId>,
        bytes: usize,
    ) -> Result<Vec<(Call, i64)>> {
        self.check_serving()?;
        let mut agents: Vec<_> = self
            .agents
            .iter()
            .filter(|(id, agent)| {
                **id >= from
                    && agent.uncertain()
                    && tenant.is_none_or(|tenant| tenant == agent.tenant())
            })
            .collect();
        agents.sort_unstable_by_key(|(id, _)| **id);
        let mut calls = Vec::new();
        let mut taken = 0;
        for (_, agent) in agents {
            if let (Some(call), Some(step)) = (agent.pending_call(), agent.steps().last()) {
                taken += envelope(&call.request);
                if taken > bytes && !calls.is_empty() {
                    break;
                }
                calls.push((call, step.time));
            }
        }
        Ok(calls)
    }

    /// Whether agent `id` still waits on its claimed `call`, as far as this replica knows. One whose
    /// state is being replaced says so of any.
    pub(crate) fn is_claimed(&self, id: AgentId, call: CallId) -> bool {
        let agent = self.agents.get(&id);
        self.installing_snapshot()
            || agent.is_some_and(|agent| agent.uncertain() && agent.open_call() == Some(call))
    }

    /// Gives agent `id` what operator `by` found out about its claimed `call`, for the journal to
    /// keep with their id. Say in a failure why the provider didn't act, in at most 1 KiB. Fails
    /// with [`Error::Busy`] as [`Runtime::resume`] does.
    pub(crate) fn settle_call(
        &mut self,
        id: AgentId,
        call: CallId,
        response: Response,
        by: Option<u64>,
    ) -> Result<()> {
        self.check_serving()?;
        let agent = self.agents.get(&id).ok_or(Error::NoAgent(id))?;
        agent.check_waiting(call)?;
        if !agent.uncertain() {
            return Err(Error::Refused("the call is not held".into()));
        }
        let most = match response {
            Response::Answer(_) => MAX_RESULT,
            Response::Failed(_) => MAX_REASON,
        };
        if response.len() > most {
            return Err(Error::Refused("oversized response".into()));
        }
        if response.len() > MAX_RESULTS.saturating_sub(self.usage.results) {
            return Err(Error::Busy);
        }
        let time = agent::now()?;
        let settled = Settled { by, time, response };
        self.split_entry();
        self.batch.append_settled(id, &settled);
        self.wake(id);
        self.apply_to(id, AgentRecord::Settled(settled));
        Ok(())
    }
}
