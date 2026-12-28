use std::collections::BTreeSet;
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt as _;
use std::thread;

use colossal_core::testing::scripts::{
    PRICE, PROVIDER, TOP, booker, build, groundwork_in, make, provider, thinker,
};
use colossal_core::{
    AgentRef, BoundaryChange, BoundaryId, Caller, Command, Digest, Input, Limits, Micros,
    RecordNumber, RequestId, StepResult, Task, Tool, tasks,
};
use colossal_node::{Action, Answer, Asker, Config, NodeId, Ran, Submission};
use colossal_store::Memory;
use tempfile::TempDir;

use super::*;

// What the groundwork makes. The first entry of the log is the leader's own.
const HOME: BoundaryId = BoundaryId::made_by(RecordNumber(3), 0);
const ROOM: BoundaryId = BoundaryId::made_by(RecordNumber(4), 0);
const NOW: Time = Time(1_798_329_540_000);
const PATIENCE: Duration = Duration::from_secs(60);

/// A machine that is alone, and whose log takes what it is given only in [`World::settle`].
pub(super) struct World {
    pub(super) node: Node,
    pub(super) calls: Calls,
    /// To the last one who asked.
    pub(super) answer: Option<Answer>,
    _root: TempDir,
}

impl World {
    /// Each gateway is ready, takes calls and answers none.
    pub(super) fn new() -> Self {
        // This is how a gateway says that it is ready.
        Self::with("printf '\\001\\000\\000\\000\\000' >&0; exec cat >/dev/null")
    }

    /// Each gateway runs this script.
    fn with(script: &str) -> Self {
        colossal_log::faults::skip_syncs();
        let root = TempDir::new().unwrap();
        let program = root.path().join("gateway");
        fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&program, Permissions::from_mode(0o700)).unwrap();
        let key = root.path().join("key");
        fs::write(&key, [7; 32]).unwrap();
        let config = Config {
            id: NodeId(1),
            members: BTreeSet::from([NodeId(1)]),
            memory: Memory {
                changes: 10 << 20,
                cache: 1 << 20,
            },
            log: 1 << 20,
            history: None,
            seed: [7; 32],
        };
        let mut node = Node::open(root.path(), config).unwrap();
        node.set_time(NOW);
        let gateways = Gateways {
            program,
            network: Network::Public,
            answers: 64 << 20,
        };
        let lock = wait_for_the_last_ones(root.path()).unwrap();
        let seal = Arc::new(Seal::read(&key).unwrap());
        let calls = Calls::new(gateways, lock, seal, &mut node);
        let mut world = Self {
            node,
            calls,
            answer: None,
            _root: root,
        };
        for _ in 0..30 {
            world.node.tick();
            world.settle();
        }
        assert_eq!(world.node.leader(), Some(NodeId(1)));
        let mut commands = groundwork_in(Limits::NONE, HOME, ROOM);
        // Without a key, which nobody has sealed.
        commands.extend([TOP, HOME, ROOM].map(|boundary| Command::PutTool {
            boundary,
            name: PROVIDER.into(),
            tool: Tool {
                key: None,
                price: Price::Fixed(PRICE),
                ..provider()
            },
        }));
        for (nonce, command) in (1..).zip(commands) {
            world.ask(nonce, command);
        }
        world
    }

    /// Goes on until the log has everything and the calls have heard of it.
    fn settle(&mut self) {
        loop {
            let mut chores = Vec::from_iter(self.node.take_batch().unwrap());
            for action in self.node.take_actions().unwrap() {
                match action {
                    Action::Do(chore) => chores.push(chore),
                    Action::Claim(attempt) => self.calls.claim(&mut self.node, attempt).unwrap(),
                    Action::Call(errand) => self.calls.send(&mut self.node, &errand).unwrap(),
                    Action::Stop(attempt) => self.calls.stop(&mut self.node, attempt),
                    Action::Answer(_, answer) => self.answer = Some(answer),
                    Action::Tell(..) | Action::Settled(..) | Action::Forget(_) => {}
                }
            }
            chores.extend(self.node.take_batch().unwrap());
            if chores.is_empty() {
                break;
            }
            for chore in chores {
                self.node.did(chore.run());
            }
        }
    }

    pub(super) fn ask(&mut self, nonce: u64, command: Command) {
        let request = colossal_core::Request {
            caller: Caller::FIRST,
            id: RequestId { made: NOW, nonce },
            digest: Digest([0; 32]),
        };
        self.node
            .submit(Asker(nonce), Submission { request, command });
        self.settle();
    }

    /// Has an agent of this boundary book something, up to the choice of a gateway for that.
    fn book(&mut self, agent: u64, boundary: BoundaryId) -> Attempt {
        let agent = self.act(agent, boundary, booker);
        let open = tasks(self.node.rows()).find_map(|task| match task.unwrap() {
            Task::Claim(attempt) if attempt.call.agent == agent => Some(attempt),
            _ => None,
        });
        open.unwrap()
    }

    /// Makes an agent and runs its first step.
    pub(super) fn act(
        &mut self,
        agent: u64,
        boundary: BoundaryId,
        step: fn(&[Input]) -> StepResult,
    ) -> AgentRef {
        self.ask(100 + agent, make(agent, boundary, "book it"));
        let job = self.node.take_job().unwrap().unwrap();
        let agent = job.run.next.agent;
        let ran = Ran::Step {
            events: 1,
            ran: Micros(1),
            digest: Digest([0; 32]),
            result: step(&[job.run.next]),
            build: build(0),
        };
        self.node.ran(job.id, ran);
        self.settle();
        agent
    }

    /// Gives an owner a gateway that has nothing to do.
    fn start_idle(&mut self, owner: BoundaryId) -> GatewayId {
        let name = || self.node.name_gateway();
        let gateway = self.calls.pool.start(owner, name).unwrap();
        let whose = whose(self.node.rows(), owner).unwrap();
        self.calls.places.wait(owner, whose);
        assert_eq!(self.calls.places.next(), Some(owner));
        self.calls.places.take(owner, gateway);
        self.hear_until(|calls| calls.pool.idle().contains(&gateway));
        gateway
    }

    /// Whether the gateway of this owner has the call.
    fn is_out(&self, attempt: Attempt, owner: BoundaryId) -> bool {
        let sent = self.calls.sent.get(&attempt);
        matches!(sent, Some(Sent::Out { keeper, .. }) if keeper.owner == owner)
    }

    pub(super) fn go_on(&mut self) {
        self.calls.go_on(&mut self.node).unwrap();
    }

    /// Waits until the calls know that a gateway is gone.
    fn hear_of_the_end(&mut self) {
        self.hear_until(|calls| !calls.ended.is_empty());
    }

    pub(super) fn hear_until(&mut self, has_come: impl Fn(&Calls) -> bool) {
        let start = Instant::now();
        while !has_come(&self.calls) {
            assert!(start.elapsed() < PATIENCE, "it never comes");
            thread::sleep(Duration::from_millis(1));
            self.calls.woken();
            let mut watcher = Watcher::new(None);
            let heard = self.calls.hear(&mut self.node, &mut watcher, |_| {});
            heard.unwrap();
        }
    }
}

/// Otherwise nobody could tell whether the call was sent, and a person would have to find out.
fn check_that_it_never_left(world: &World, attempt: Attempt) {
    assert_eq!(state(world.node.rows(), attempt).unwrap(), None);
}

#[test]
fn a_gateway_that_dies_before_the_log_has_its_claim_never_had_the_call() {
    let mut world = World::with("exit");
    let attempt = world.book(1, HOME);
    world.go_on();
    world.hear_of_the_end();
    world.go_on();
    world.settle();
    world.go_on();
    world.settle();
    check_that_it_never_left(&world, attempt);
}

#[test]
fn a_call_whose_gateway_dies_while_it_waits_never_left() {
    let mut world = World::with("exit");
    let attempt = world.book(1, HOME);
    world.go_on();
    let (_, found) = find(world.node.rows(), attempt).unwrap().unwrap();
    let later = Instant::now() + PATIENCE;
    world.calls.lines.pause(Keeper::of(&found), later);
    world.settle();
    world.hear_of_the_end();
    world.go_on();
    world.settle();
    check_that_it_never_left(&world, attempt);
}

#[test]
fn a_call_that_waited_for_a_place_goes_out_once_there_is_one() {
    let mut world = World::new();
    world.calls.places.fill(0);
    let attempt = world.book(1, HOME);
    for _ in 0..3 {
        world.go_on();
        world.settle();
    }
    assert_eq!(world.calls.pool.gateway(HOME), None);
    let state = state(world.node.rows(), attempt).unwrap();
    assert!(matches!(state, Some(CallState::Ready { .. })));

    world.calls.places.ended(GatewayId(200));
    world.go_on();
    world.settle();
    world.go_on();
    assert!(world.is_out(attempt, HOME));
}

#[test]
fn an_idle_gateway_gives_way_and_a_busy_one_doesnt() {
    let mut world = World::new();
    world.calls.places.fill(2);
    let busy = world.book(1, HOME);
    world.go_on();
    world.settle();
    world.go_on();
    assert!(world.is_out(busy, HOME));
    let idle = world.start_idle(ROOM);
    // The busy one is the longest unused.
    let last = world.book(2, TOP);
    world.go_on();
    assert_eq!(world.calls.pool.gateway(ROOM), None);
    // The other still takes up its place.
    assert_eq!(world.calls.pool.gateway(TOP), None);

    world.hear_of_the_end();
    assert_eq!(world.calls.ended, [idle]);
    world.go_on();
    world.settle();
    world.go_on();
    assert!(world.is_out(last, TOP) && world.is_out(busy, HOME));
}

#[test]
fn an_owner_has_one_gateway_ended_and_no_more_while_it_waits() {
    let mut world = World::new();
    world.calls.places.fill(2);
    let first = world.start_idle(HOME);
    let second = world.start_idle(ROOM);
    world.book(1, TOP);
    for _ in 0..3 {
        world.go_on();
    }
    assert_eq!(world.calls.pool.gateway(HOME), None);
    assert_eq!(world.calls.pool.gateway(ROOM), Some(second));
    world.hear_of_the_end();
    assert_eq!(world.calls.ended, [first]);
}

#[test]
fn a_gateway_that_the_log_names_or_is_about_to_keeps_its_place() {
    let mut world = World::new();
    world.calls.places.fill(1);
    let gateway = world.start_idle(HOME);
    let attempt = world.book(1, HOME);
    let last = world.book(2, TOP);
    // The first is claimed now, which the log doesn't have yet.
    for _ in 0..3 {
        world.go_on();
        assert_eq!(world.calls.pool.idle(), [gateway]);
    }
    let (_, found) = find(world.node.rows(), attempt).unwrap().unwrap();
    let later = Instant::now() + PATIENCE;
    world.calls.lines.pause(Keeper::of(&found), later);
    world.settle();
    // The log has it, and the call waits here.
    world.go_on();
    assert_eq!(world.calls.pool.idle(), [gateway]);
    assert!(!world.is_out(last, TOP));
}

#[test]
fn a_call_goes_to_the_gateway_of_whoever_has_its_tool_by_then() {
    let mut world = World::new();
    world.calls.places.fill(0);
    world.act(1, ROOM, thinker);
    let attempt = *world.calls.sent.keys().next().unwrap();
    world.go_on();
    let remove = Command::RemoveTool {
        boundary: ROOM,
        name: PROVIDER.into(),
    };
    let hand = Command::Boundary {
        id: ROOM,
        change: BoundaryChange::Hand(PROVIDER.into()),
    };
    world.ask(50, remove);
    world.ask(51, hand);
    for place in 0..2 {
        world.calls.places.ended(GatewayId(place));
        world.go_on();
    }
    assert!(world.calls.pool.gateway(HOME).is_some());
    assert!(world.is_out(attempt, HOME));
}

#[test]
fn whoever_has_enough_takes_no_place_of_another_client_and_holds_nobody_up() {
    let mut world = World::new();
    let whose = whose(world.node.rows(), HOME).unwrap();
    world.calls.places.fill_customer(whose);
    let idle = world.start_idle(TOP);
    world.book(1, HOME);
    for _ in 0..3 {
        world.go_on();
    }
    assert_eq!(world.calls.pool.idle(), [idle]);
    let calls = [(2, TOP), (3, ROOM)].map(|(agent, owner)| (world.book(agent, owner), owner));
    world.go_on();
    world.settle();
    world.go_on();
    for (attempt, owner) in calls {
        assert!(world.is_out(attempt, owner));
    }
    assert_eq!(world.calls.pool.gateway(HOME), None);
}

#[test]
fn an_owner_whose_calls_are_over_gets_no_gateway() {
    let mut world = World::new();
    world.calls.places.fill(0);
    world.act(1, ROOM, thinker);
    let attempt = *world.calls.sent.keys().next().unwrap();
    world.go_on();
    world.calls.stop(&mut world.node, attempt);
    world.calls.places.ended(GatewayId(0));
    world.go_on();
    assert_eq!(world.calls.pool.gateway(ROOM), None);
    assert!(!world.calls.places.is_waiting(ROOM));
}
