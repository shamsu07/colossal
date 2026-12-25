//! The calls a node has yet to hand to its gateways, and the results it has yet to give back to
//! their partitions.
//!
//! Every wait of an invocation adds to the history that its partition keeps until it ends. So the
//! invocation that began first goes first, and a partition short of room for histories has few
//! calls out: finishing what was started is what frees the room.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use crate::agent::Response;
use crate::gateway::{Gateways, PER_TENANT};
use crate::node::Node;
use crate::{AgentId, Call, CallId, Error, Partition, Result, TenantId};

/// The room for histories that a partition must have left for each call it has out: what a model's
/// answer and the request after it may well take.
const ROOM_PER_CALL: usize = 256 << 10;

#[derive(Default)]
pub(super) struct Dispatch {
    /// No set is empty.
    waiting: BTreeMap<(Partition, TenantId), BTreeSet<Waiting>>,
    /// The calls that gateways have or that wait for their claims to commit, of the partitions this
    /// node serves.
    out: BTreeMap<Partition, HashSet<CallId>>,
    results: VecDeque<(Call, Response)>,
}

/// A committed call, in the order to make them. Its request stays in the invocation until a gateway
/// has space. Recheck ownership and ID then, since a leader may change meanwhile.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Waiting {
    /// When its invocation began.
    began: i64,
    agent: AgentId,
    id: CallId,
    bytes: usize,
}

impl Dispatch {
    pub(super) fn enqueue(&mut self, node: &mut Node, calls: Vec<Call>) {
        for call in calls {
            let partition = Partition::of(call.agent, node.cluster.depth);
            // An invocation that has ended since needs no call.
            if let Some(began) = node.runtime(call.agent).began(call.agent) {
                let waiting = Waiting {
                    began,
                    agent: call.agent,
                    id: call.id,
                    bytes: call.request.len(),
                };
                let calls = self.waiting.entry((partition, call.tenant)).or_default();
                calls.insert(waiting);
            }
        }
    }

    /// Takes what a gateway says came of `call`.
    pub(super) fn returned(
        &mut self,
        node: &mut Node,
        call: Call,
        result: Result<Vec<u8>>,
    ) -> Result<()> {
        self.free(node, &call);
        let response = match result {
            Ok(result) => Response::Answer(result),
            Err(Error::CallFailed(reason)) => Response::Failed(reason),
            Err(Error::OutcomeUnknown) => {
                node.lose(&call);
                return Ok(());
            }
            Err(err) => return Err(err),
        };
        self.results.push_back((call, response));
        Ok(())
    }

    /// Notes that no gateway has `call`, or will.
    fn free(&mut self, node: &Node, call: &Call) {
        let partition = Partition::of(call.agent, node.cluster.depth);
        if let Some(out) = self.out.get_mut(&partition) {
            out.remove(&call.id);
        }
    }

    /// A completed provider call must never be issued again just because its partition
    /// is full. Keep its result until that partition makes room.
    pub(super) fn resume(&mut self, node: &mut Node) -> Result<()> {
        for _ in 0..self.results.len() {
            let (call, response) = self.results.pop_front().expect("one turn per result");
            let busy = node.answer(call, response)?;
            self.results.extend(busy);
        }
        Ok(())
    }

    /// Hands over the calls that can go out now. The tenant with the fewest out goes first, so that
    /// none holds up another, and each tenant's oldest invocation before its others. Of those to
    /// once endpoints it only claims them, and hands them over once the log has the claims. Returns
    /// whether it claimed any, for the node to journal.
    #[expect(clippy::too_many_lines, reason = "step 3 replaces this")]
    pub(super) fn start(&mut self, node: &mut Node, gateways: &mut Gateways) -> Result<bool> {
        let decided = node.claims.take_decided();
        // A retained result still owns one gateway slot and both bodies.
        // Skip only the partitions that have not consumed their results yet.
        let depth = node.cluster.depth;
        let mut paused = BTreeSet::new();
        let mut slots = 0;
        let mut requests = 0;
        let mut replies = 0;
        for (call, reply) in self.results.iter().chain(node.claims.undelivered()) {
            paused.insert(Partition::of(call.agent, depth));
            slots += 1;
            requests += call.request.len();
            replies += reply.len();
        }
        gateways.retain(replies);
        gateways.dispatch()?;
        // So does a call that waits for its claim.
        let mut claims: HashMap<TenantId, usize> = HashMap::new();
        for call in node.claims.proposed() {
            *claims.entry(call.tenant).or_default() += 1;
            slots += 1;
            requests += call.request.len();
        }
        for (call, is_claimed) in decided {
            if is_claimed {
                // Its room is its own since the claim.
                gateways.start(call)?;
            } else {
                self.free(node, &call);
            }
        }
        // Another node makes the calls of a partition that this one has stopped serving.
        self.out
            .retain(|partition, _| node.partitions[partition].is_serving());
        if gateways.capacity() <= slots {
            return Ok(false);
        }
        let mut claimed = false;
        let out = |gateways: &Gateways, claims: &HashMap<_, _>, tenant| {
            gateways.calls_out(tenant) + claims.get(&tenant).copied().unwrap_or(0)
        };
        let mut first: BTreeSet<_> = self
            .waiting
            .iter()
            .filter(|((partition, _), _)| {
                !paused.contains(partition) && self.may_start(node, *partition)
            })
            .map(|(key, calls)| {
                let call = calls.first().expect("no set is empty");
                (out(gateways, &claims, key.1), *call, *key)
            })
            .collect();
        while gateways.capacity() > slots
            && let Some((counted, waiting, key)) = first.pop_first()
        {
            let (partition, tenant) = key;
            let now = out(gateways, &claims, tenant);
            if counted < now {
                first.insert((now, waiting, key));
                continue;
            }
            if now >= PER_TENANT
                || waiting.bytes > gateways.request_room(requests)
                || !self.may_start(node, partition)
            {
                continue;
            }
            let calls = self.waiting.get_mut(&key).expect("it has a first call");
            calls.pop_first();
            match calls.first() {
                Some(next) => {
                    first.insert((now, *next, key));
                }
                None => {
                    self.waiting.remove(&key);
                }
            }
            let agent = waiting.agent;
            if let Some(call) = node.runtime(agent).releasable(agent)
                && call.id == waiting.id
            {
                if gateways.sends_once(&call) {
                    *claims.entry(tenant).or_default() += 1;
                    slots += 1;
                    requests += call.request.len();
                    node.claim(call)?;
                    claimed = true;
                } else {
                    gateways.start_beside(call, requests)?;
                }
                self.out.entry(partition).or_default().insert(waiting.id);
            }
        }
        Ok(claimed)
    }

    /// Whether `partition` has room for the history of one more call. It may always have one out,
    /// or it would never free any.
    fn may_start(&self, node: &Node, partition: Partition) -> bool {
        let out = self.out.get(&partition).map_or(0, HashSet::len);
        out < (node.partitions[&partition].history_room() / ROOM_PER_CALL).max(1)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use super::*;
    use crate::agent::{Output, Status};
    use crate::{Cluster, Template};

    /// A node that leads all its partitions.
    fn node(dir: &Path, depth: u8, agents: impl IntoIterator<Item = (u64, u64)>) -> Node {
        let nodes = BTreeMap::from([(1, ([127, 0, 0, 1], 0).into())]);
        let mut node = Node::open(&dir.join("node"), 1, Cluster { nodes, depth }).unwrap();
        for (id, tenant) in agents {
            let id = AgentId(id);
            node.add(id, TenantId(tenant), &Template::new(b"")).unwrap();
        }
        for runtime in node.partitions.values_mut() {
            runtime.campaign().unwrap();
        }
        node.propose().unwrap();
        node
    }

    /// Runs the steps that are due, each up to a call of `request`, and returns the calls.
    fn step(node: &mut Node, request: &[u8]) -> Vec<Call> {
        let mut calls = Vec::new();
        loop {
            let jobs = node.take_jobs().unwrap();
            if jobs.is_empty() {
                return calls;
            }
            for job in jobs {
                let output = Output::Call(request.to_vec());
                node.finish(job.answer(Status::Waiting, vec![output]));
            }
            calls.extend(node.propose().unwrap());
        }
    }

    /// Begins an invocation of each of `agents`, one after another, up to its first call.
    fn begin(node: &mut Node, agents: &[u64], request: &[u8]) -> Vec<Call> {
        let begun = agents.iter().flat_map(|&id| {
            node.runtime(AgentId(id)).send(AgentId(id), b"").unwrap();
            step(node, request)
        });
        begun.collect()
    }

    /// Takes the calls handed to `gateways`, which have no endpoints, in their order.
    fn handed(gateways: &mut Gateways) -> Vec<Call> {
        let results = gateways.take_results().into_iter();
        results.map(|(call, _)| call).collect()
    }

    #[test]
    fn a_call_to_a_once_endpoint_goes_out_only_after_its_claim_commits() {
        let dir = tempfile::tempdir().unwrap();
        let mut node = node(dir.path(), 0, [(1, 1), (2, 1)]);
        let program = dir.path().join("gateway");
        fs::write(&program, "#!/bin/sh\nexec sleep 60\n").unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        let mut gateways = Gateways::new(&program);
        let endpoint = "1\tpay\thttp://localhost/\tkey\n";
        gateways.add_once_endpoints(endpoint).unwrap();
        let mut dispatch = Dispatch::default();
        let calls = begin(&mut node, &[1], b"pay");
        dispatch.enqueue(&mut node, calls);
        assert!(dispatch.start(&mut node, &mut gateways).unwrap());
        assert!(!dispatch.start(&mut node, &mut gateways).unwrap());
        assert_eq!(gateways.calls_out(TenantId(1)), 0, "sent on a mere claim");

        node.propose().unwrap();
        node.collect_receipts();
        dispatch.start(&mut node, &mut gateways).unwrap();
        assert_eq!(gateways.calls_out(TenantId(1)), 1);

        // Losing the lead before the log has the claim leaves the call to whoever leads next.
        let calls = begin(&mut node, &[2], b"pay");
        dispatch.enqueue(&mut node, calls);
        dispatch.start(&mut node, &mut gateways).unwrap();
        node.claims.decide(node.tokens, false);
        dispatch.start(&mut node, &mut gateways).unwrap();
        assert_eq!(gateways.calls_out(TenantId(1)), 1);
        assert_eq!(dispatch.out[&Partition::ALL].len(), 1);
    }

    fn agents(calls: &[Call]) -> Vec<u64> {
        calls.iter().map(|call| call.agent.0).collect()
    }

    #[test]
    fn a_busy_partition_keeps_its_result_without_blocking_other_gateways() {
        let dir = tempfile::tempdir().unwrap();
        let mut node = node(dir.path(), 1, [(0, 1), (2, 1)]);
        assert_ne!(Partition::of(AgentId(0), 1), Partition::of(AgentId(2), 1));
        let calls = begin(&mut node, &[0, 2], &[1]);
        let mut dispatch = Dispatch::default();
        let answer = Response::Answer(vec![7]);
        dispatch.results.push_back((calls[0].clone(), answer));
        dispatch.enqueue(&mut node, calls);
        let mut gateways = Gateways::new(dir.path());
        dispatch.start(&mut node, &mut gateways).unwrap();
        assert_eq!(agents(&handed(&mut gateways)), [2]);
        assert_eq!(dispatch.waiting.len(), 1);

        dispatch.resume(&mut node).unwrap();
        dispatch.start(&mut node, &mut gateways).unwrap();
        assert!(dispatch.results.is_empty());
        assert!(dispatch.waiting.is_empty());
        assert!(gateways.take_results().is_empty(), "first call sent twice");
    }

    #[test]
    fn an_old_invocations_next_call_goes_before_a_new_ones_first() {
        let dir = tempfile::tempdir().unwrap();
        let mut node = node(dir.path(), 0, [(1, 1), (2, 1)]);
        let old = begin(&mut node, &[2], &[1]);
        let new = begin(&mut node, &[1], &[1]);
        node.resume(&old[0], b"answer").unwrap();
        let next = step(&mut node, &[1]);
        let mut dispatch = Dispatch::default();
        dispatch.enqueue(&mut node, new);
        dispatch.enqueue(&mut node, next);
        let mut gateways = Gateways::new(dir.path());
        dispatch.start(&mut node, &mut gateways).unwrap();
        assert_eq!(agents(&handed(&mut gateways)), [2, 1]);
    }

    #[test]
    fn a_partition_short_of_history_room_keeps_few_calls_out_but_never_none() {
        let dir = tempfile::tempdir().unwrap();
        let ids = [8, 7, 6, 5, 4, 3, 2, 1];
        let mut node = node(dir.path(), 0, ids.map(|id| (id, 1)));
        // Eight of these leave just under 1 MiB of the 64.
        let calls = begin(&mut node, &ids, &vec![1; (8 << 20) - (128 << 10)]);
        let mut dispatch = Dispatch::default();
        dispatch.enqueue(&mut node, calls);
        let mut gateways = Gateways::new(dir.path());
        let mut start = |dispatch: &mut Dispatch, node: &mut Node| {
            dispatch.start(node, &mut gateways).unwrap();
            handed(&mut gateways)
        };
        let first = start(&mut dispatch, &mut node);
        assert_eq!(agents(&first), [8, 7, 6]);
        assert!(start(&mut dispatch, &mut node).is_empty());

        // The history of the first grows until there is no room for another call's.
        dispatch.free(&node, &first[0]);
        node.resume(&first[0], &vec![1; 900 << 10]).unwrap();
        let next = step(&mut node, &[1]);
        dispatch.enqueue(&mut node, next);
        dispatch.free(&node, &first[1]);
        assert!(start(&mut dispatch, &mut node).is_empty());
        dispatch.free(&node, &first[2]);
        assert_eq!(agents(&start(&mut dispatch, &mut node)), [8]);
    }

    #[test]
    fn a_tenant_with_many_waiting_calls_does_not_hold_up_another() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("gateway");
        fs::write(&program, "#!/bin/sh\nexec sleep 60\n").unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        // One partition runs out of room for histories first, and two let the tenant reach its limit.
        for depth in [0, 1] {
            let mut gateways = Gateways::new(&program);
            for tenant in [1, 2] {
                gateways.add_endpoint(TenantId(tenant), "lookup", "http://localhost/", "");
            }
            let capacity = gateways.capacity();
            let dir = dir.path().join(depth.to_string());
            let many = (1..=300).map(|id| (id, 1));
            let mut node = node(&dir, depth, many.chain([(301, 2)]));
            for id in (1..=300).map(AgentId) {
                node.runtime(id).send(id, b"").unwrap();
            }
            let mut calls = step(&mut node, b"lookup");
            calls.extend(begin(&mut node, &[301], b"lookup"));
            let mut dispatch = Dispatch::default();
            dispatch.enqueue(&mut node, calls);
            dispatch.start(&mut node, &mut gateways).unwrap();
            assert!(!dispatch.waiting.is_empty());
            let out = [1, 2].map(|tenant| gateways.calls_out(TenantId(tenant)));
            assert_eq!(out[1], 1);
            assert_eq!(capacity - gateways.capacity(), out[0] + out[1]);
        }
    }

    #[test]
    fn claims_take_the_room_that_their_calls_will() {
        let dir = tempfile::tempdir().unwrap();
        let mut gateways = Gateways::new(dir.path());
        let endpoint = "1\tpay\thttp://localhost/\tkey\n";
        gateways.add_once_endpoints(endpoint).unwrap();
        let ids = 1..=300;
        let mut node = node(dir.path(), 1, ids.clone().map(|id| (id, 1)));
        for id in ids.map(AgentId) {
            node.runtime(id).send(id, b"").unwrap();
        }
        let calls = step(&mut node, b"pay");
        let mut dispatch = Dispatch::default();
        dispatch.enqueue(&mut node, calls);
        for _ in 0..2 {
            dispatch.start(&mut node, &mut gateways).unwrap();
            assert_eq!(node.claims.proposed().count(), PER_TENANT);
        }

        // Eight of these fill the 64 MiB of requests.
        let ids: Vec<_> = (1..=9).collect();
        let dir = dir.path().join("large");
        let mut node = self::node(&dir, 1, ids.iter().map(|&id| (id, 1)));
        let request = [&b"pay\n"[..], &vec![1; (8 << 20) - (128 << 10)]].concat();
        let calls = begin(&mut node, &ids, &request);
        let mut dispatch = Dispatch::default();
        dispatch.enqueue(&mut node, calls);
        for _ in 0..2 {
            dispatch.start(&mut node, &mut gateways).unwrap();
            assert_eq!(node.claims.proposed().count(), 8);
        }
    }

    #[test]
    fn a_request_too_big_for_now_waits_without_holding_up_another_tenant() {
        let dir = tempfile::tempdir().unwrap();
        let of = |id| Partition::of(AgentId(id), 1);
        let ids: Vec<_> = (1..).filter(|&id| of(id) != of(0)).take(2).collect();
        let mut node = node(dir.path(), 1, [(ids[0], 1), (ids[1], 2)]);
        let mut calls = begin(&mut node, &ids[..1], &[1; 20]);
        calls.extend(begin(&mut node, &ids[1..], &[1; 5]));
        // The other partition has yet to take a result, whose request leaves 10 bytes.
        let retained = Call {
            agent: AgentId(0),
            tenant: TenantId(1),
            id: CallId(0),
            request: vec![0; (64 << 20) - 10],
        };
        let mut dispatch = Dispatch::default();
        let answer = Response::Answer(Vec::new());
        dispatch.results.push_back((retained, answer));
        dispatch.enqueue(&mut node, calls);
        let mut gateways = Gateways::new(dir.path());
        dispatch.start(&mut node, &mut gateways).unwrap();
        assert_eq!(agents(&handed(&mut gateways)), ids[1..]);
        dispatch.results.clear();
        dispatch.start(&mut node, &mut gateways).unwrap();
        assert_eq!(agents(&handed(&mut gateways)), ids[..1]);
    }

    #[test]
    fn calls_out_do_not_count_against_a_partition_once_another_node_serves_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut leader = node(&dir.path().join("leader"), 0, [(1, 1)]);
        let mut dispatch = Dispatch::default();
        let calls = begin(&mut leader, &[1], &[1]);
        dispatch.enqueue(&mut leader, calls);
        let mut gateways = Gateways::new(dir.path());
        dispatch.start(&mut leader, &mut gateways).unwrap();
        assert_eq!(dispatch.out.len(), 1);
        let nodes = leader.cluster.nodes.clone();
        let cluster = Cluster { depth: 0, nodes };
        let mut follower = Node::open(&dir.path().join("follower"), 1, cluster).unwrap();
        dispatch.start(&mut follower, &mut gateways).unwrap();
        assert!(dispatch.out.is_empty());
    }
}
