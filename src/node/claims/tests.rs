use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::{Rng, SeedableRng};

use super::*;
use crate::Cluster;
use crate::agent::{Output, Status, Template};

const OPERATOR: Option<u64> = Some(7);

/// Three nodes whose agents each make one call an event, to an endpoint that would act on a repeat.
/// The test makes the calls in the gateways' place.
struct World {
    dir: PathBuf,
    agents: u64,
    nodes: BTreeMap<u64, Node>,
    /// Nodes cut off from the others.
    cut: BTreeSet<u64>,
    /// The calls out, each with the node that makes it.
    out: Vec<(u64, Call)>,
    sent: BTreeSet<CallId>,
}

impl World {
    /// Led by one of the nodes.
    fn new(dir: &Path, agents: u64) -> Self {
        let mut world = Self {
            dir: dir.to_path_buf(),
            agents,
            nodes: BTreeMap::new(),
            cut: BTreeSet::new(),
            out: Vec::new(),
            sent: BTreeSet::new(),
        };
        for id in 1..=3 {
            world.open(id);
        }
        while world.leader().is_none() {
            world.turn();
        }
        world
    }

    fn open(&mut self, id: u64) {
        let nodes = (1..=3).map(|id| (id, ([127, 0, 0, 1], 0).into()));
        let cluster = Cluster {
            nodes: nodes.collect(),
            depth: 0,
        };
        let mut node = Node::open(&self.dir.join(id.to_string()), id, cluster).unwrap();
        for agent in 1..=self.agents {
            node.add(AgentId(agent), TenantId(agent % 2), &Template::new(b""))
                .unwrap();
        }
        self.nodes.insert(id, node);
    }

    /// The reachable leader.
    fn leader(&self) -> Option<u64> {
        let mut serving = self
            .nodes
            .values()
            .filter(|node| !self.cut.contains(&node.id) && node.serves(Partition::ALL).is_some());
        serving.next().map(|node| node.id)
    }

    fn node(&mut self, id: u64) -> &mut Node {
        self.nodes.get_mut(&id).unwrap()
    }

    /// A tick of every node, with what its server does around it.
    fn turn(&mut self) {
        let mut messages = Vec::new();
        for (&id, node) in &mut self.nodes {
            node.tick().unwrap();
            for job in node.take_jobs().unwrap() {
                let paid = job.state.get("paid").map_or(0, String::len);
                let answer = if job.response.is_some() {
                    let paid = Output::Put {
                        key: "paid".into(),
                        value: "x".repeat(paid + 1),
                    };
                    job.answer(Status::Done, vec![paid])
                } else {
                    job.answer(Status::Waiting, vec![Output::Call(b"pay".to_vec())])
                };
                node.finish(answer);
            }
            for call in node.propose().unwrap() {
                if node.runtime(call.agent).releasable(call.agent).as_ref() == Some(&call) {
                    node.claim(call).unwrap();
                }
            }
            let to_others = node.take_messages();
            messages.extend(to_others.into_iter().map(|(to, request)| (id, to, request)));
            for (call, is_claimed) in node.claims.take_decided() {
                if is_claimed {
                    assert!(self.sent.insert(call.id), "sent twice");
                    self.out.push((id, call));
                }
            }
        }
        for (from, to, request) in messages {
            if !self.cut.contains(&from) && !self.cut.contains(&to) {
                self.node(to).receive(0, request).unwrap();
            }
        }
    }

    fn turns(&mut self, count: u64) {
        for _ in 0..count {
            self.turn();
        }
    }

    /// Has agent 1 make a call, and returns it with the leader that makes it.
    fn call(&mut self) -> (u64, Call) {
        let leader = self.leader().unwrap();
        let agent = AgentId(1);
        self.node(leader).runtime(agent).send(agent, b"").unwrap();
        self.turns(10);
        self.out.pop().unwrap()
    }

    fn calls(&mut self) -> Vec<ClaimedCall> {
        let Some(leader) = self.leader() else {
            return Vec::new();
        };
        let node = self.node(leader);
        node.read_bytes = 0;
        match node.list_calls(Partition::ALL, AgentId(0), None) {
            Ok(Reply::Calls(calls)) => calls,
            other => panic!("unexpected {other:?}"),
        }
    }

    /// Settles agent 1's `call` as an operator, and returns the leader's reply.
    fn settle(&mut self, agent: AgentId, call: CallId) -> Reply {
        let leader = self.leader().unwrap();
        let settle = Request::Settle {
            agent,
            call,
            response: Response::Failed("no such payment".into()),
            by: OPERATOR,
        };
        self.node(leader).receive(9, settle).unwrap();
        self.turns(3);
        let mut replies = self.node(leader).take_replies();
        assert_eq!(replies.len(), 1);
        replies.remove(0).1
    }

    fn paid(&self, agent: u64) -> BTreeSet<usize> {
        let nodes = self.nodes.values();
        let states = nodes.map(|node| node.state(AgentId(agent)).unwrap());
        let paid = states.map(|state| state.get("paid").map_or(0, String::len));
        paid.collect()
    }
}

#[test]
fn an_answer_reaches_its_agent_though_its_node_leads_no_more() {
    // It may come once another node leads, or just before, with too little time to commit.
    for leads in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut world = World::new(dir.path(), 1);
        let (claimer, call) = world.call();
        world.cut.insert(claimer);
        if !leads {
            world.turns(60);
        }
        assert_eq!(world.node(claimer).serves(Partition::ALL).is_some(), leads);
        let answer = Response::Answer(b"paid".to_vec());
        let kept = world.node(claimer).answer(call, answer).unwrap();
        assert_eq!(kept, None);
        world.turns(60);
        assert!(world.leader().is_some_and(|leader| leader != claimer));
        assert_eq!(world.calls().len(), 1);
        assert_eq!(world.paid(1), [0].into());

        world.cut.clear();
        world.turns(3 * RESEND);
        assert_eq!(world.paid(1), [1].into());
        let claims = &world.node(claimer).claims;
        assert!(claims.undelivered.is_empty() && claims.made.is_empty());
    }
}

#[test]
fn a_call_can_be_settled_only_once_nobody_makes_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::new(dir.path(), 1);
    let (claimer, call) = world.call();
    let still = Reply::Failed("a node may still be making the call".into());
    assert!(!world.calls()[0].held);
    assert_eq!(world.settle(call.agent, call.id), still);

    // The leader that made it knows at once that its answer is lost, unlike another.
    world.node(claimer).lose(&call);
    assert!(world.calls()[0].held);
    world.cut.insert(claimer);
    world.turns(60);
    assert!(!world.calls()[0].held);
    assert_eq!(world.settle(call.agent, call.id), still);
    world.turns(MAX_OUT - 100);
    assert!(!world.calls()[0].held);
    world.turns(100);
    assert!(world.calls()[0].held);

    let other = CallId(call.id.0 ^ 1);
    assert!(matches!(world.settle(call.agent, other), Reply::Failed(_)));
    assert_eq!(world.settle(call.agent, call.id), Reply::Done);
    assert!(world.calls().is_empty());
    assert!(matches!(
        world.settle(call.agent, call.id),
        Reply::Failed(_)
    ));
    world.cut.clear();
    world.turns(20);
    assert_eq!(world.paid(1), [1].into());
}

#[test]
fn an_operator_gets_only_their_tenants_calls_in_pages() {
    let dir = tempfile::tempdir().unwrap();
    let nodes = BTreeMap::from([(1, ([127, 0, 0, 1], 0).into())]);
    let mut node = Node::open(dir.path(), 1, Cluster { nodes, depth: 0 }).unwrap();
    for id in 1..=5 {
        let tenant = TenantId(u64::from(id == 2));
        node.add(AgentId(id), tenant, &Template::new(b"")).unwrap();
    }
    node.runtime(AgentId(1)).campaign().unwrap();
    node.propose().unwrap();
    for id in (1..=5).map(AgentId) {
        node.runtime(id).send(id, b"").unwrap();
    }
    for job in node.take_jobs().unwrap() {
        let size = if job.agent == AgentId(3) {
            2 << 20
        } else {
            400 << 10
        };
        let request = Output::Call(vec![b'x'; size]);
        node.finish(job.answer(Status::Waiting, vec![request]));
    }
    for call in node.propose().unwrap() {
        let (agent, id) = (call.agent, call.id);
        let mut settle = |response| node.settle(agent, id, response, OPERATOR);
        let unclaimed = settle(Response::Failed("no such payment".into()));
        assert!(matches!(unclaimed, Err(Error::Refused(_))));
        node.claim(call.clone()).unwrap();
        node.lose(&call);
        let mut settle = |response| node.settle(agent, id, response, OPERATOR);
        let long = settle(Response::Failed("x".repeat((1 << 10) + 1)));
        assert!(matches!(long, Err(Error::Refused(_))));
        let long = settle(Response::Answer(vec![0; (8 << 20) + 1]));
        assert!(matches!(long, Err(Error::Refused(_))));
    }
    let mut page = |from, tenant| {
        let page = node.list_calls(Partition::ALL, AgentId(from), Some(TenantId(tenant)));
        let Reply::Calls(calls) = page.unwrap() else {
            panic!("no page");
        };
        calls.iter().map(|it| it.call.agent.0).collect::<Vec<_>>()
    };
    assert_eq!(page(0, 0), [1]);
    assert_eq!(page(2, 0), [3]);
    assert_eq!(page(4, 0), [4, 5]);
    assert_eq!(page(6, 0), [0; 0]);
    assert_eq!(page(0, 1), [2]);
}

/// Nodes crash and lose each other while they make calls whose answers may be lost. Whatever
/// happens, no call goes out twice, none is held while it is out, and each ends.
#[test]
#[expect(clippy::too_many_lines, reason = "step 3 replaces this")]
fn faults_neither_repeat_a_call_nor_leave_one_without_an_end() {
    const AGENTS: u64 = 6;
    const EVENTS: usize = 25;
    for seed in 0..5 {
        eprintln!("seed {seed}");
        let mut random = ChaCha20Rng::seed_from_u64(seed);
        let mut pick = |n: u64| random.next_u64() % n;
        let dir = tempfile::tempdir().unwrap();
        let mut world = World::new(dir.path(), AGENTS);
        let leader = world.leader().unwrap();
        for id in (1..=AGENTS).map(AgentId) {
            for _ in 0..EVENTS {
                world.node(leader).runtime(id).send(id, b"").unwrap();
            }
        }
        world.turns(5);
        for _ in 0..600 {
            let id = 1 + pick(3);
            match pick(80) {
                0 => {
                    world.nodes.remove(&id);
                    world.open(id);
                    world.out.retain(|(node, _)| *node != id);
                }
                1 | 2 => drop(world.cut.insert(id)),
                3 | 4 => world.cut.clear(),
                _ => {}
            }
            if pick(12) == 0 && !world.out.is_empty() {
                let at = pick(world.out.len() as u64);
                let (id, call) = world.out.remove(usize::try_from(at).unwrap());
                if pick(5) == 0 {
                    world.node(id).lose(&call);
                } else {
                    let answer = Response::Answer(b"paid".to_vec());
                    assert_eq!(world.node(id).answer(call, answer).unwrap(), None);
                }
            }
            world.turn();
            for held in world.calls().into_iter().filter(|call| call.held) {
                let is_out = world.out.iter().any(|(_, call)| call.id == held.call.id);
                assert!(!is_out, "held while it is out");
            }
        }

        world.cut.clear();
        let all: BTreeSet<_> = [EVENTS].into();
        let mut settled = 0;
        let mut turns = 0;
        while (1..=AGENTS).any(|agent| world.paid(agent) != all) {
            for (id, call) in std::mem::take(&mut world.out) {
                let answer = Response::Answer(b"paid".to_vec());
                assert_eq!(world.node(id).answer(call, answer).unwrap(), None);
            }
            world.turns(10);
            turns += 10;
            assert!(turns < 3 * MAX_OUT, "{:?}", world.calls());
            for held in world.calls().into_iter().filter(|call| call.held) {
                let reply = world.settle(held.call.agent, held.call.id);
                settled += usize::from(reply == Reply::Done);
            }
        }
        eprintln!("{} sent, {settled} settled", world.sent.len());
        assert!(settled > 0);
    }
}
