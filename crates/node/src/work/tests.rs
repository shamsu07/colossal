use std::iter;

use colossal_core::limits::{DUE_IN_TICK, REQUEST};
use colossal_core::testing::scripts::{
    HOME, ROOM, Script, TOP, booker, groundwork, make, name, picky, thinker, to,
};
use colossal_core::testing::{self, State};
use colossal_core::{
    Agent, AgentChange, BoundaryChange, BoundaryId, CallState, Caller, Command, Digest, Entry,
    Evidence, Key, Limits, Micros, Millis, Money, Part, RecordNumber, Request, RequestId, Row,
    Seed, apply, find_agent,
};

use super::*;
use crate::action::{Errand, Job, JobId, Ran};
use crate::ids::NodeId;

const MACHINE: NodeId = NodeId(1);

/// A leader alone with its rows. Each record that it proposes is applied when the test says so.
struct Desk {
    rows: State,
    work: Work,
    records: u64,
    time: Time,
    tick: u64,
    script: Script,
}

impl Desk {
    fn new(script: Script) -> Self {
        let rows = State::new();
        let mut desk = Self {
            work: Work::begin(1, &rows).unwrap(),
            rows,
            records: 0,
            time: Time(1_798_329_540_000),
            tick: 0,
            script,
        };
        for command in groundwork(Limits::NONE) {
            desk.ask(command);
        }
        desk
    }

    fn with_agent(mut self, text: &str) -> Self {
        self.make(1, text);
        self
    }

    fn make(&mut self, id: u64, text: &str) {
        self.ask(make(id, HOME, text));
    }

    fn send(&mut self, text: &str) {
        self.ask(to(HOME, 1, text.into()));
    }

    fn change(&mut self, agent: AgentRef, change: AgentChange) {
        self.ask(Command::Agent { agent, change });
    }

    fn ask(&mut self, command: Command) {
        let request = Request {
            caller: Caller::FIRST,
            id: RequestId {
                made: self.time,
                nonce: self.records,
            },
            digest: Digest([0; 32]),
        };
        self.apply(Record::Outside { request, command });
    }

    fn apply(&mut self, record: Record) {
        self.records += 1;
        let news = News::from(&record);
        let entry = Entry {
            number: RecordNumber(self.records),
            time: self.time,
            record,
        };
        let applied = apply(&mut self.rows, entry).unwrap_or_default();
        self.work.applied(&self.rows, news, &applied).unwrap();
        self.check();
    }

    fn check(&self) {
        testing::check(&self.rows);
        self.work.check(&self.rows).unwrap();
    }

    /// Applies all that the leader has proposed, and what follows from it.
    fn apply_proposed(&mut self) {
        loop {
            self.work.look_at_time(&self.rows, self.time).unwrap();
            let records = self.work.take_records();
            if records.is_empty() {
                break;
            }
            for record in records {
                self.apply(record);
            }
        }
    }

    /// Another leader takes over.
    fn depose(&mut self) -> Vec<Action> {
        let next = Work::begin(self.work.term + 1, &self.rows).unwrap();
        let old = std::mem::replace(&mut self.work, next);
        self.check();
        old.end()
    }

    fn take_job(&mut self) -> Option<Job> {
        let seed = || Seed([0; 32]);
        let job = self.work.take_job(&self.rows, self.time, seed).unwrap();
        self.check();
        job
    }

    /// How many jobs others get before this agent does, if none ends.
    fn place_in_line(&mut self, boundary: BoundaryId, agent: u64) -> usize {
        let agent = find_agent(&self.rows, boundary, &name(agent)).unwrap();
        let mut jobs = iter::from_fn(|| self.take_job());
        jobs.position(|job| Some(job.id.agent) == agent).unwrap()
    }

    fn ran(&mut self, job: JobId, ran: Ran) {
        self.work.ran(job, ran, self.tick);
        self.check();
    }

    fn step(&self, job: &Job) -> Ran {
        let past = job.run.past.iter().map(|(input, _)| input);
        let inputs: Vec<_> = past.chain([&job.run.next]).cloned().collect();
        Ran::Step {
            events: u32::try_from(job.run.next.events.len()).unwrap(),
            ran: Micros(1),
            digest: Digest([0; 32]),
            result: (self.script)(&inputs),
        }
    }

    fn run_step(&mut self) {
        let job = self.take_job().unwrap();
        self.ran(job.id, self.step(&job));
        self.apply_proposed();
    }

    /// The only call that the leader wants to go out.
    fn take_call(&mut self) -> Errand {
        match self.work.take_actions().as_mut_slice() {
            [Action::Call(errand)] => errand.clone(),
            other => panic!("not a call: {other:?}"),
        }
    }

    /// The only `once` call that wants a gateway, claimed by a new one.
    fn claim(&mut self) -> (Attempt, GatewayId) {
        let gateway = MACHINE.gateway(1 << 20);
        let [Action::Claim(attempt)] = self.work.take_actions()[..] else {
            panic!("no call to claim");
        };
        self.work.claim(&self.rows, attempt, gateway).unwrap();
        self.apply_proposed();
        (attempt, gateway)
    }

    fn call_state(&self, attempt: Attempt) -> Option<CallState> {
        let part = Part::Call(attempt.call.effect);
        match self.rows.get(&Key::Agent(attempt.call.agent, part)) {
            Some(Row::Call(call)) => Some(call.state),
            _ => None,
        }
    }

    /// The only agent.
    fn agent(&self) -> (AgentRef, &Agent) {
        let head = self.rows.iter().find_map(|(key, row)| match (key, row) {
            (Key::Agent(agent, Part::Head), Row::Agent(head)) => Some((*agent, &**head)),
            _ => None,
        });
        head.unwrap()
    }
}

const ANSWERED: Evidence = Evidence::Answered {
    answer: Vec::new(),
    cost: Money(1),
};

#[test]
fn an_agent_has_one_job_at_a_time_whatever_arrives() {
    let mut desk = Desk::new(picky).with_agent("a");
    let job = desk.take_job().unwrap();
    desk.send("b");
    assert_eq!(desk.take_job(), None);
    desk.ran(job.id, desk.step(&job));
    assert_eq!(desk.take_job(), None, "its record isn't applied");
    desk.apply_proposed();
    let next = desk.take_job().unwrap();
    assert_eq!(next.run.next.turn.0, 2);
}

/// The workers take only a few jobs at a time, so whoever isn't among those has no share of them.
#[test]
fn a_customer_with_many_ready_agents_does_not_hold_up_another() {
    let mut desk = Desk::new(picky);
    for id in 0..50 {
        desk.make(id, "a");
    }
    desk.ask(make(50, ROOM, "a"));
    assert_eq!(desk.place_in_line(ROOM, 50), 1);
}

#[test]
fn a_customer_gets_no_more_turns_for_boundaries_inside() {
    let mut desk = Desk::new(picky);
    for id in 0..20 {
        let inner = BoundaryId::made_by(RecordNumber(desk.records + 1), 0);
        desk.ask(Command::MakeBoundary {
            parent: ROOM,
            name: name(id),
            limits: Limits::NONE,
        });
        desk.ask(make(id, inner, "a"));
    }
    desk.make(20, "a");
    assert_eq!(desk.place_in_line(HOME, 20), 1);
}

#[test]
fn a_job_whose_turn_a_person_ends_is_forgotten_and_what_it_did_ignored() {
    let mut desk = Desk::new(picky).with_agent("a");
    desk.send("b");
    let job = desk.take_job().unwrap();
    let (agent, _) = desk.agent();
    desk.change(agent, AgentChange::EndTurn(job.run.next.turn));
    assert_eq!(desk.work.take_actions().len(), 1);
    desk.ran(job.id, desk.step(&job));
    assert_eq!(desk.work.take_records(), []);
    let next = desk.take_job().unwrap();
    assert_eq!(next.run.next.events.len(), 1, "the next message");
}

#[test]
fn a_step_that_comes_too_late_is_followed_by_the_one_that_is_next() {
    let mut desk = Desk::new(picky).with_agent("a");
    desk.send("b");
    let job = desk.take_job().unwrap();
    desk.ran(job.id, desk.step(&job));
    let late = desk.work.take_records();
    let (agent, _) = desk.agent();
    desk.change(agent, AgentChange::EndTurn(job.run.next.turn));
    assert_eq!(desk.take_job(), None, "the late record is still under way");
    for record in late {
        desk.apply(record);
    }
    assert!(desk.take_job().is_some());
}

#[test]
fn a_job_that_crashes_holds_its_agent_until_a_person_lets_it_go_on() {
    for ran in [Ran::Crashed, Ran::Diverged] {
        let mut desk = Desk::new(picky).with_agent("a");
        let job = desk.take_job().unwrap();
        desk.ran(job.id, ran);
        desk.apply_proposed();
        let (agent, head) = desk.agent();
        assert!(head.held.is_some());
        desk.send("b");
        assert_eq!(desk.take_job(), None);
        desk.change(agent, AgentChange::Resume);
        assert!(desk.take_job().is_some());
    }
}

/// It says so itself, and what runs in a worker may have broken out.
#[test]
fn a_worker_that_took_events_it_never_got_has_crashed() {
    for wrong in [0, 2] {
        let mut desk = Desk::new(picky).with_agent("a");
        let job = desk.take_job().unwrap();
        desk.send("came later");
        let mut ran = desk.step(&job);
        if let Ran::Step { events, .. } = &mut ran {
            *events = wrong;
        }
        desk.ran(job.id, ran);
        desk.apply_proposed();
        let (_, head) = desk.agent();
        assert!(head.held.is_some(), "{wrong}");
    }
}

#[test]
fn a_job_that_was_not_run_comes_again_after_a_pause() {
    let mut desk = Desk::new(picky).with_agent("a");
    let job = desk.take_job().unwrap();
    desk.ran(job.id, Ran::NotRun);
    desk.work.tick(1);
    assert_eq!(desk.take_job(), None);
    desk.work.tick(60);
    let again = desk.take_job().unwrap();
    assert_eq!(again.run.next.step, job.run.next.step);
    assert_ne!(again.id, job.id);
    desk.ran(job.id, Ran::Crashed);
    assert_eq!(desk.work.take_records(), [], "it is over");
}

#[test]
fn a_call_that_may_repeat_goes_out_again_under_the_next_leader() {
    let mut desk = Desk::new(thinker).with_agent("a");
    desk.run_step();
    let first = desk.take_call();
    assert_eq!((first.attempt.number, first.gateway), (1, None));
    let ended = desk.depose();
    assert!(matches!(ended[..], [Action::Stop(attempt)] if attempt == first.attempt));
    desk.apply_proposed();
    desk.time = desk.time.after(Millis(60_000));
    desk.apply_proposed();
    let second = desk.take_call();
    assert_eq!(second.attempt.number, 2);
    desk.work.settled(first.attempt, ANSWERED);
    assert_eq!(desk.work.take_records(), [], "it was the last leader's");
    desk.work.settled(second.attempt, ANSWERED);
    desk.apply_proposed();
    assert_eq!(desk.call_state(second.attempt), None);
    desk.run_step();
}

#[test]
fn a_call_whose_wait_ends_in_the_tick_that_would_repeat_it_is_settled() {
    let mut desk = Desk::new(thinker).with_agent("a");
    desk.run_step();
    let attempt = desk.take_call().attempt;
    let evidence = Evidence::Failed {
        cost: Money::ZERO,
        pause: Millis(60_000),
    };
    desk.work.settled(attempt, evidence);
    desk.apply_proposed();
    desk.time = desk.time.after(REQUEST);
    desk.apply_proposed();
    let actions = desk.work.take_actions();
    assert!(actions.is_empty(), "nothing goes out: {actions:?}");
    let second = Attempt {
        number: 2,
        ..attempt
    };
    assert_eq!(desk.call_state(second), None);
}

#[test]
fn a_call_that_may_not_repeat_is_lost_only_when_its_gateway_is_gone() {
    let mut desk = Desk::new(booker).with_agent("a");
    desk.run_step();
    let (attempt, gateway) = desk.claim();
    let is_claimed = |state| matches!(state, Some(CallState::Claimed { .. }));
    for _ in 0..2 {
        assert!(desk.depose().is_empty(), "it isn't the leader's to stop");
        desk.apply_proposed();
        assert!(is_claimed(desk.call_state(attempt)));
        assert!(desk.work.gateways().eq([gateway]));
    }
    desk.work.gone(MACHINE.gateway(1 << 30));
    assert_eq!(desk.work.take_records(), [], "that is another one");
    desk.work.gone(gateway);
    desk.apply_proposed();
    assert!(matches!(
        desk.call_state(attempt),
        Some(CallState::Unknown { .. })
    ));
    assert_eq!(desk.work.gateways().count(), 0);
}

#[test]
fn nobody_is_asked_for_a_gateway_whose_calls_are_settled() {
    let mut desk = Desk::new(booker).with_agent("a");
    desk.run_step();
    let (attempt, _) = desk.claim();
    desk.work.settle(attempt, ANSWERED);
    desk.apply_proposed();
    assert_eq!(desk.work.gateways().count(), 0);
    assert_eq!(desk.call_state(attempt), None);
}

#[test]
fn a_call_that_is_over_is_not_claimed() {
    let mut desk = Desk::new(booker).with_agent("a");
    desk.run_step();
    let [Action::Claim(attempt)] = desk.work.take_actions()[..] else {
        panic!("no call to claim");
    };
    desk.work.choose_again(&desk.rows, attempt).unwrap();
    assert_eq!(desk.work.take_actions().len(), 1, "it still wants one");
    desk.time = desk.time.after(Millis(3_600_000));
    desk.apply_proposed();
    let gateway = MACHINE.gateway(0);
    desk.work.claim(&desk.rows, attempt, gateway).unwrap();
    desk.work.choose_again(&desk.rows, attempt).unwrap();
    assert_eq!(desk.work.take_records(), []);
    assert_eq!(desk.work.take_actions().len(), 0);
}

#[test]
fn a_boundary_that_goes_on_has_its_steps_and_calls_again() {
    let mut desk = Desk::new(booker).with_agent("a");
    desk.make(2, "b");
    desk.run_step();
    let [Action::Claim(attempt)] = desk.work.take_actions()[..] else {
        panic!("no call to claim");
    };
    let change = |change| Command::Boundary { id: HOME, change };
    desk.ask(change(BoundaryChange::Pause));
    assert!(desk.take_job().is_none());
    desk.ask(change(BoundaryChange::Resume));
    assert!(desk.take_job().is_some(), "of the second agent");
    assert!(matches!(desk.work.take_actions()[..], [Action::Claim(again)] if again == attempt));
}

/// Others may have thousands of calls that wait for a gateway or stand still, and anyone who has a
/// boundary may pause it and let it go on as often as they like.
#[test]
fn a_boundary_that_goes_on_leaves_the_calls_of_others_alone() {
    let mut desk = Desk::new(booker).with_agent("a");
    desk.run_step();
    assert!(matches!(desk.work.take_actions()[..], [Action::Claim(_)]));
    let small = BoundaryId::made_by(RecordNumber(desk.records + 1), 0);
    desk.ask(Command::MakeBoundary {
        parent: TOP,
        name: "small".into(),
        limits: Limits::NONE,
    });
    let change = |change| Command::Boundary { id: small, change };
    desk.ask(change(BoundaryChange::Pause));
    desk.ask(change(BoundaryChange::Resume));
    assert!(desk.work.take_actions().is_empty());
}

#[test]
fn ticks_come_one_at_a_time_as_long_as_something_is_due() {
    let mut desk = Desk::new(picky);
    let limits = Command::Boundary {
        id: HOME,
        change: BoundaryChange::Limit(Limits::NONE),
    };
    // Each request is forgotten after a while.
    for _ in 0..=2 * DUE_IN_TICK {
        desk.time = desk.time.after(Millis(1));
        desk.ask(limits.clone());
    }
    let first = desk.work.next_wake();
    assert_eq!(first, next_wake(&desk.rows).unwrap());
    desk.work.look_at_time(&desk.rows, desk.time).unwrap();
    assert_eq!(desk.work.take_records(), [], "nothing is due");
    desk.time = desk.time.after(REQUEST);
    for _ in 0..3 {
        for _ in 0..2 {
            desk.work.look_at_time(&desk.rows, desk.time).unwrap();
        }
        assert_eq!(desk.work.take_records(), [Record::Tick]);
        assert_eq!(desk.work.next_wake(), None, "until it is applied");
        desk.apply(Record::Tick);
    }
    desk.work.look_at_time(&desk.rows, desk.time).unwrap();
    assert_eq!(desk.work.take_records(), []);
}

#[test]
fn a_new_leader_finds_every_agent_that_has_something_to_do() {
    let mut desk = Desk::new(picky).with_agent("a");
    let old = desk.take_job().unwrap();
    let ended = desk.depose();
    assert!(matches!(ended[..], [Action::Forget(job)] if job == old.id));
    let new = desk.take_job().unwrap();
    desk.ran(old.id, desk.step(&old));
    assert_eq!(desk.work.take_records(), [], "the last leader's job");
    assert_eq!(new.run.next.events, old.run.next.events);
    assert_ne!(new.id, old.id);
}
