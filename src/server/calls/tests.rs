use std::collections::BTreeSet;
use std::{fs, thread};

use colossal_core::testing::scripts::{booker, build, groundwork_in, make};
use colossal_core::{
    Caller, Command, Digest, Limits, Micros, RecordNumber, RequestId, Task, tasks,
};
use colossal_node::{Action, Asker, Config, NodeId, Ran, Submission};
use colossal_store::Memory;
use tempfile::TempDir;

use super::*;

// What the groundwork makes. The first entry of the log is the leader's own.
const HOME: BoundaryId = BoundaryId::made_by(RecordNumber(3), 0);
const ROOM: BoundaryId = BoundaryId::made_by(RecordNumber(4), 0);
const NOW: Time = Time(1_798_329_540_000);
const PATIENCE: Duration = Duration::from_secs(60);

/// A machine that is alone, and whose log takes what it is given only in [`World::settle`].
struct World {
    node: Node,
    calls: Calls,
    _root: TempDir,
}

impl World {
    /// Each gateway ends as soon as it is started.
    fn new() -> Self {
        colossal_log::faults::skip_syncs();
        let root = TempDir::new().unwrap();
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
            program: "true".into(),
            network: Network::Public,
            answers: 64 << 20,
        };
        let lock = wait_for_the_last_ones(root.path()).unwrap();
        let seal = Arc::new(Seal::read(&key).unwrap());
        let calls = Calls::new(gateways, lock, seal, &mut node);
        let mut world = Self {
            node,
            calls,
            _root: root,
        };
        for _ in 0..30 {
            world.node.tick();
            world.settle();
        }
        assert_eq!(world.node.leader(), Some(NodeId(1)));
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
                    Action::Tell(..)
                    | Action::Answer(..)
                    | Action::Settled(..)
                    | Action::Forget(_) => {}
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

    fn ask(&mut self, nonce: u64, command: Command) {
        let request = colossal_core::Request {
            caller: Caller::FIRST,
            id: RequestId { made: NOW, nonce },
            digest: Digest([0; 32]),
        };
        self.node
            .submit(Asker(nonce), Submission { request, command });
        self.settle();
    }

    /// Has an agent book something, up to the choice of a gateway for that.
    fn book(&mut self) -> Attempt {
        let mut commands = groundwork_in(Limits::NONE, HOME, ROOM);
        commands.push(make(1, HOME, "book it"));
        for (nonce, command) in (1..).zip(commands) {
            self.ask(nonce, command);
        }
        let job = self.node.take_job().unwrap().unwrap();
        let ran = Ran::Step {
            events: 1,
            ran: Micros(1),
            digest: Digest([0; 32]),
            result: booker(&[job.run.next]),
            build: build(0),
        };
        self.node.ran(job.id, ran);
        self.settle();
        let open = tasks(self.node.rows()).find_map(|task| match task.unwrap() {
            Task::Claim(attempt) => Some(attempt),
            _ => None,
        });
        open.unwrap()
    }

    fn go_on(&mut self) {
        self.calls.go_on(&mut self.node).unwrap();
    }

    /// Waits until the calls know that a gateway is gone.
    fn hear_of_the_end(&mut self) {
        let start = Instant::now();
        while self.calls.ended.is_empty() {
            assert!(start.elapsed() < PATIENCE, "it is still there");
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
    let mut world = World::new();
    let attempt = world.book();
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
    let mut world = World::new();
    let attempt = world.book();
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
