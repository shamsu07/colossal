//! Tasks that wait for a processor, in an order in which no boundary holds up another. Those of one
//! boundary run in the order in which they came.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::time::Duration;

use colossal_core::BoundaryId;

/// The next task comes from the boundary that has the fewest running, and among those from the one
/// that has used the least time.
//
// What a task takes is known only once it has run, so this is start-time fair queuing (Goyal, Vin
// and Cheng, 1996), which charges afterwards.
pub(super) struct Queue<T> {
    waiting: BTreeMap<BoundaryId, VecDeque<T>>,
    /// The time that each boundary's tasks have taken since somebody last had to wait.
    used: HashMap<BoundaryId, Duration>,
    /// What its boundary had used when the last task left the queue. One that comes back starts
    /// here, so nobody can save up time by staying away.
    clock: Duration,
}

impl<T> Queue<T> {
    pub(super) fn new() -> Self {
        Self {
            waiting: BTreeMap::new(),
            used: HashMap::new(),
            clock: Duration::ZERO,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.waiting.is_empty()
    }

    pub(super) fn push(&mut self, boundary: BoundaryId, task: T) {
        if !self.waiting.contains_key(&boundary) {
            let used = self.used(boundary).max(self.clock);
            self.used.insert(boundary, used);
        }
        self.waiting.entry(boundary).or_default().push_back(task);
    }

    /// Takes the next task of a boundary that has fewer than `most` running.
    pub(super) fn pop(&mut self, running: &HashMap<BoundaryId, usize>, most: usize) -> Option<T> {
        let running = |boundary| running.get(boundary).copied().unwrap_or_default();
        let boundary = self
            .waiting
            .keys()
            .filter(|boundary| running(boundary) < most)
            .min_by_key(|boundary| (running(boundary), self.used(**boundary)))
            .copied()?;
        self.clock = self.clock.max(self.used(boundary));
        let tasks = self.waiting.get_mut(&boundary)?;
        let task = tasks.pop_front();
        if tasks.is_empty() {
            self.waiting.remove(&boundary);
        }
        if self.waiting.is_empty() {
            // Nobody has to wait for anybody, so nobody owes anybody anything.
            self.clock = self.used.values().copied().fold(self.clock, Duration::max);
            self.used.clear();
        }
        task
    }

    pub(super) fn charge(&mut self, boundary: BoundaryId, time: Duration) {
        let used = self.used(boundary).saturating_add(time);
        self.used.insert(boundary, used);
    }

    fn used(&self, boundary: BoundaryId) -> Duration {
        self.used.get(&boundary).copied().unwrap_or(self.clock)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);
    const A: BoundaryId = BoundaryId(1);
    const B: BoundaryId = BoundaryId(2);

    fn idle() -> HashMap<BoundaryId, usize> {
        HashMap::new()
    }

    /// Runs the next task to its end, on one processor.
    fn run(queue: &mut Queue<(BoundaryId, u32)>, time: Duration) -> u32 {
        let (boundary, task) = queue.pop(&idle(), 1).unwrap();
        queue.charge(boundary, time);
        task
    }

    #[test]
    fn a_boundary_with_many_tasks_holds_up_no_other() {
        let mut queue = Queue::new();
        for task in 1..=3 {
            queue.push(A, (A, task));
        }
        queue.push(B, (B, 4));
        let order: Vec<_> = (0..4).map(|_| run(&mut queue, SECOND)).collect();
        assert_eq!(order, [1, 4, 2, 3]);
        assert!(queue.is_empty());
    }

    #[test]
    fn long_tasks_count_for_more_than_short_ones() {
        let mut queue = Queue::new();
        for task in 1..=2 {
            queue.push(A, (A, task));
        }
        for task in 3..=6 {
            queue.push(B, (B, task));
        }
        assert_eq!(run(&mut queue, 3 * SECOND), 1);
        let order: Vec<_> = (0..4).map(|_| run(&mut queue, SECOND)).collect();
        assert_eq!(order[..3], [3, 4, 5]);
    }

    #[test]
    fn a_boundary_that_comes_back_has_saved_up_nothing() {
        let mut queue = Queue::new();
        queue.push(A, (A, 1));
        run(&mut queue, 100 * SECOND);
        queue.push(A, (A, 2));
        run(&mut queue, SECOND);
        for task in 3..=4 {
            queue.push(B, (B, task));
        }
        queue.push(A, (A, 5));
        let order: Vec<_> = (0..3).map(|_| run(&mut queue, 2 * SECOND)).collect();
        assert_eq!(order, [3, 5, 4]);
    }

    #[test]
    fn each_boundary_gets_its_share_of_the_processors() {
        let mut queue = Queue::new();
        queue.charge(B, SECOND);
        for task in 1..=3 {
            queue.push(A, (A, task));
            queue.push(B, (B, 10 + task));
        }
        let running = HashMap::from([(A, 1)]);
        assert_eq!(queue.pop(&running, 2), Some((B, 11)));
        let running = HashMap::from([(A, 1), (B, 1)]);
        assert_eq!(queue.pop(&running, 2), Some((A, 1)));
        let running = HashMap::from([(A, 2), (B, 2)]);
        assert_eq!(queue.pop(&running, 2), None);
    }

    #[test]
    fn boundaries_that_have_gone_are_forgotten() {
        let mut queue = Queue::new();
        for boundary in (0..100).map(BoundaryId) {
            queue.push(boundary, (boundary, 0));
            run(&mut queue, SECOND);
        }
        assert!(queue.used.len() < 3, "{}", queue.used.len());
    }
}
