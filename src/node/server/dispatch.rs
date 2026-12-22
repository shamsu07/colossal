//! The calls a node has yet to hand to its gateways, and the results it has yet to give back to
//! their partitions.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::gateway::Gateways;
use crate::node::Node;
use crate::{AgentId, Call, CallId, Error, Partition, Result};

/// Hold one committed ID per waiting agent. The request bytes stay in the invocation until
/// the gateway has space. Recheck ownership and ID since a leader may change while queued.
#[derive(Default)]
pub(super) struct Dispatch {
    pub(super) queue: VecDeque<AgentId>,
    ids: BTreeMap<AgentId, CallId>,
    pub(super) results: VecDeque<(Call, Vec<u8>)>,
}

impl Dispatch {
    pub(super) fn enqueue(&mut self, calls: Vec<Call>) {
        for call in calls {
            if self.ids.insert(call.agent, call.id).is_none() {
                self.queue.push_back(call.agent);
            }
        }
    }

    /// A completed provider call must never be issued again just because its partition
    /// is full. Keep its result until that partition makes room.
    pub(super) fn resume(&mut self, node: &mut Node) -> Result<()> {
        for _ in 0..self.results.len() {
            let (call, result) = self.results.pop_front().expect("one turn per result");
            match node.resume(&call, &result) {
                Ok(()) => {}
                Err(Error::Busy) => self.results.push_back((call, result)),
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }

    pub(super) fn start(&mut self, node: &mut Node, gateways: &mut Gateways) -> Result<()> {
        // A retained result still owns one gateway slot and both bodies.
        // Skip only the partitions that have not consumed their results yet.
        let depth = node.cluster.depth;
        let mut paused = BTreeSet::new();
        let mut requests = 0;
        let mut replies = 0;
        for (call, reply) in &self.results {
            paused.insert(Partition::of(call.agent, depth));
            requests += call.request.len();
            replies += reply.len();
        }
        gateways.dispatch(replies)?;
        for _ in 0..self.queue.len() {
            if gateways.capacity() <= self.results.len() {
                break;
            }
            let id = self.queue[0];
            // A checkpoint defers this group's Raft messages, including
            // higher terms. Recheck the call after applying those messages.
            if paused.contains(&Partition::of(id, depth)) || node.runtime(id).store().is_none() {
                self.queue.rotate_left(1);
                continue;
            }
            if let Some(call) = node.runtime(id).releasable(id)
                && call.id == self.ids[&id]
            {
                match gateways.start_reserving(call, requests, replies) {
                    Ok(()) => {}
                    Err(Error::Busy) => {
                        self.queue.rotate_left(1);
                        continue;
                    }
                    Err(err) => return Err(err),
                }
            }
            self.ids.remove(&id);
            self.queue.pop_front();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_busy_partition_keeps_its_result_without_blocking_other_gateways() {
        use crate::agent::{Output, Status};
        use crate::{Cluster, Template, TenantId};

        let dir = tempfile::tempdir().unwrap();
        let cluster = Cluster {
            depth: 1,
            nodes: BTreeMap::from([(1, ([127, 0, 0, 1], 0).into())]),
        };
        let mut node = Node::open(dir.path(), 1, cluster).unwrap();
        let first = AgentId(0);
        let second = AgentId(2);
        assert_ne!(Partition::of(first, 1), Partition::of(second, 1));
        for id in [first, second] {
            node.add(id, TenantId(1), &Template::new(b"")).unwrap();
            let runtime = node.runtime(id);
            runtime.campaign().unwrap();
        }
        node.propose().unwrap();
        for id in [first, second] {
            node.runtime(id).send(id, b"request").unwrap();
        }
        for job in node.take_jobs().unwrap() {
            node.finish(job.answer(Status::Waiting, vec![Output::Call(vec![1])]));
        }
        let mut calls = node.propose().unwrap();
        calls.sort_by_key(|call| call.agent);
        assert_eq!(calls.len(), 2);
        let mut dispatch = Dispatch::default();
        dispatch.results.push_back((calls[0].clone(), vec![7]));
        dispatch.enqueue(calls);
        let mut gateways = Gateways::new(dir.path());
        dispatch.start(&mut node, &mut gateways).unwrap();
        assert_eq!(dispatch.queue, [first]);
        let sent = gateways.take_results();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0.agent, second);

        dispatch.resume(&mut node).unwrap();
        dispatch.start(&mut node, &mut gateways).unwrap();
        assert!(dispatch.results.is_empty());
        assert!(dispatch.queue.is_empty());
        assert!(gateways.take_results().is_empty(), "first call sent twice");
    }
}
