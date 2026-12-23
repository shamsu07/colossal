//! Steps waiting for a core, ordered so that no tenant holds up another. A tenant's own steps run
//! in the order they came.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::time::Duration;

use crate::agent::{Job, TenantId};

/// The next step comes from the tenant that has used the least core time.
//
// L6-D5 asks for deficit round-robin, which needs a step's cost before it runs. A step's cost is
// known only once it answers, so this is start-time fair queuing (Goyal, Vin and Cheng, 1996),
// which charges afterwards and is as fair. Linux's CFS orders tasks the same way, and
// CockroachDB's admission queues order tenants by what they have used.
#[derive(Default)]
pub(super) struct Queue {
    waiting: BTreeMap<TenantId, VecDeque<Job>>,
    /// The core time each tenant's steps have taken.
    used: HashMap<TenantId, Duration>,
    /// What its tenant had used when the latest step left the queue. A tenant with nothing
    /// waiting starts here when it comes back, so it can't save up time while it is away.
    clock: Duration,
}

impl Queue {
    pub(super) fn push(&mut self, job: Job) {
        if !self.waiting.contains_key(&job.tenant) {
            let used = self.used.entry(job.tenant).or_default();
            *used = (*used).max(self.clock);
        }
        self.waiting.entry(job.tenant).or_default().push_back(job);
    }

    /// Takes the next step, unless `ready` says it can't run yet. Never skips it for a later one.
    pub(super) fn pop_if(&mut self, ready: impl FnOnce(&Job) -> bool) -> Option<Job> {
        let (&tenant, jobs) = self
            .waiting
            .iter()
            .min_by_key(|(tenant, _)| self.used(**tenant))?;
        if !ready(jobs.front()?) {
            return None;
        }
        self.clock = self.used(tenant);
        let jobs = self.waiting.get_mut(&tenant)?;
        let job = jobs.pop_front();
        if jobs.is_empty() {
            self.waiting.remove(&tenant);
        }
        job
    }

    pub(super) fn charge(&mut self, tenant: TenantId, time: Duration) {
        let used = self.used.entry(tenant).or_default();
        *used = used.saturating_add(time);
    }

    fn used(&self, tenant: TenantId) -> Duration {
        self.used.get(&tenant).copied().unwrap_or_default()
    }

    pub(super) fn len(&self) -> usize {
        self.waiting.values().map(VecDeque::len).sum()
    }

    pub(super) fn jobs(&self) -> impl Iterator<Item = &Job> {
        self.waiting.values().flatten()
    }
}

/// Whose steps the workers have room for. Each tenant has places of its own, so that one whose steps
/// fill them holds up no other: the queue puts the other's first.
pub(crate) struct Room {
    /// What a tenant may have there.
    each: usize,
    /// What may still come from tenants that have some there. One without always gets a place, and
    /// its partitions bound how many such tenants there are.
    left: usize,
    here: HashMap<TenantId, usize>,
}

impl Room {
    pub(crate) fn new(each: usize, left: usize) -> Self {
        Self {
            each,
            left,
            here: HashMap::new(),
        }
    }

    pub(crate) fn unlimited() -> Self {
        Self::new(usize::MAX, usize::MAX)
    }

    pub(crate) fn fits(&self, tenant: TenantId) -> bool {
        let here = self.here.get(&tenant);
        here.is_none_or(|&steps| steps < self.each && self.left > 0)
    }

    pub(crate) fn take(&mut self, tenant: TenantId) {
        self.left = self.left.saturating_sub(1);
        *self.here.entry(tenant).or_default() += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::tests::{SECOND, step_for, take};

    #[test]
    fn a_tenant_with_many_steps_holds_up_no_other() {
        let mut queue = Queue::default();
        for agent in 1..=3 {
            queue.push(step_for(agent, 1));
        }
        queue.push(step_for(4, 2));
        let order: Vec<_> = (0..4).map(|_| take(&mut queue, SECOND)).collect();
        assert_eq!(order, [1, 4, 2, 3]);
    }

    #[test]
    fn a_tenant_that_comes_back_takes_turns_rather_than_catching_up() {
        let mut queue = Queue::default();
        // Tenant 1 has had the cores to itself for 101 seconds.
        queue.push(step_for(1, 1));
        take(&mut queue, 100 * SECOND);
        queue.push(step_for(2, 1));
        take(&mut queue, SECOND);
        queue.push(step_for(3, 2));
        queue.push(step_for(4, 2));
        queue.push(step_for(5, 1));
        let order: Vec<_> = (0..3).map(|_| take(&mut queue, 2 * SECOND)).collect();
        assert_eq!(order, [3, 5, 4]);
    }
}
