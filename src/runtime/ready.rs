//! Agents that may have a step to start. Tenants take turns, and so do each tenant's agents, so one
//! with many busy agents holds up no other.

use std::collections::{HashMap, HashSet, VecDeque};

use crate::agent::{AgentId, TenantId};

#[derive(Default)]
pub(super) struct Ready {
    /// Tenants with an agent waiting, each once.
    turns: VecDeque<TenantId>,
    waiting: HashMap<TenantId, VecDeque<AgentId>>,
    agents: HashSet<AgentId>,
}

impl Ready {
    pub(super) fn insert(&mut self, tenant: TenantId, agent: AgentId) {
        if !self.agents.insert(agent) {
            return;
        }
        let waiting = self.waiting.entry(tenant).or_default();
        if waiting.is_empty() {
            self.turns.push_back(tenant);
        }
        waiting.push_back(agent);
    }

    pub(super) fn pop(&mut self) -> Option<AgentId> {
        let tenant = self.turns.pop_front()?;
        let waiting = self.waiting.get_mut(&tenant)?;
        let agent = waiting.pop_front()?;
        if waiting.is_empty() {
            self.waiting.remove(&tenant);
        } else {
            self.turns.push_back(tenant);
        }
        self.agents.remove(&agent);
        Some(agent)
    }

    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tenant_with_many_agents_ready_holds_up_no_other() {
        let mut ready = Ready::default();
        for agent in [1, 2, 3, 1] {
            ready.insert(TenantId(1), AgentId(agent));
        }
        ready.insert(TenantId(2), AgentId(4));
        assert_eq!(ready.pop(), Some(AgentId(1)));
        // Back at once, but behind the tenant's others.
        ready.insert(TenantId(1), AgentId(1));
        let order: Vec<_> = std::iter::from_fn(|| ready.pop()).map(|id| id.0).collect();
        assert_eq!(order, [4, 2, 3, 1]);
    }
}
