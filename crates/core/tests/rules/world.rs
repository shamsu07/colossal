//! A leader, its gateways, a provider and time, all of which can fail between any two records.

use std::collections::BTreeMap;
use std::hash::Hash;

use colossal_core::testing::{
    Deed, History, Provider, check, check_arrivals, check_named_state, check_right_of, hash,
    is_allowed, levels,
};
use colossal_core::{
    Agent, AgentChange, AgentRef, Attempt, BoundaryChange, BoundaryId, Budget, Call, CallName,
    Caller, Command, Digest, Entry, Error, Evidence, GatewayId, Input, Key, Less, Life, Limits,
    Micros, Millis, Money, Next, Part, Place, Record, RecordNumber, Refusal, RequestId, Row, Run,
    Section, Seed, Stage, Step, StepNumber, StepResult, StuckCause, Task, Terms, Time, TurnNumber,
    find_tool, next_run, tasks,
};

use crate::moves::Move;
use crate::scripts::Script;
use crate::state::{State, apply};

#[derive(Clone, Debug, Hash)]
pub(crate) struct World {
    pub(crate) state: State,
    pub(crate) time: Time,
    pub(crate) provider: Provider,
    script: Script,
    pub(crate) records: u64,
    /// The gateway of the leader. A new leader has a new one.
    gateway: GatewayId,
    /// Steps that ran and aren't saved.
    pub(crate) running: BTreeMap<AgentRef, Step>,
    pub(crate) flights: BTreeMap<Attempt, Flight>,
    /// Those of earlier leaders that seemed dead and weren't.
    pub(crate) frozen: BTreeMap<Attempt, Flight>,
    last: Option<Record>,
    /// The requests that the last record settled.
    pub(crate) settled: Vec<(Caller, RequestId)>,
    /// Until when people agreed to calls, and to what.
    pub(crate) agreed: BTreeMap<CallName, (Digest, Time)>,
    /// Whether the last record told the leader to look through all tasks.
    pub(crate) look_again: bool,
    history: History,
}

/// An attempt in a gateway: not sent yet, or with what the gateway learnt.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Flight {
    terms: Terms,
    boundary: BoundaryId,
    pub(crate) evidence: Option<Evidence>,
}

impl World {
    pub(crate) fn new(script: Script) -> Self {
        Self {
            state: State::new(),
            // 26 December 2026, 23:59 UTC, so that a day ends soon.
            time: Time(1_798_329_540_000),
            provider: Provider::default(),
            script,
            records: 0,
            gateway: GatewayId(1),
            running: BTreeMap::new(),
            flights: BTreeMap::new(),
            frozen: BTreeMap::new(),
            last: None,
            settled: Vec::new(),
            agreed: BTreeMap::new(),
            look_again: false,
            history: History::default(),
        }
    }

    /// Tells worlds apart, but not by how many records led to them.
    pub(crate) fn key(&self) -> u64 {
        hash(&Self {
            records: 0,
            settled: Vec::new(),
            look_again: false,
            ..self.clone()
        })
    }

    /// Applies a record, checks everything, and hands the leader its tasks.
    pub(crate) fn apply(&mut self, record: Record) -> Result<(), Refusal> {
        let before = self.state.clone();
        let entry = Entry {
            number: RecordNumber(self.records + 1),
            time: self.time,
            record: record.clone(),
        };
        let is_allowed = match &record {
            Record::Outside { request, command } => {
                is_allowed(&before, request.caller, command, self.time)
            }
            _ => true,
        };
        let applied = match apply(&mut self.state, entry) {
            Ok(applied) => {
                check_right_of(is_allowed, None);
                applied
            }
            Err(Error::Refused(refusal)) => {
                check_right_of(is_allowed, Some(refusal));
                assert_eq!(self.state, before, "{record:?} was refused");
                return Err(refusal);
            }
            Err(Error::Rows(error)) => panic!("{record:?}: {error}"),
        };
        self.records += 1;
        self.note_verdict(&record);
        check(&self.state);
        check_named_state(&before, &self.state, &record);
        check_arrivals(&before, &self.state, &record);
        self.history.note(&before, &self.state);
        self.check_ledger();
        for task in applied.tasks {
            assert!(self.state.contains_key(&Key::Task(task.clone())));
            self.take(&task);
        }
        self.last = Some(record);
        self.settled = applied.settled;
        self.look_again = applied.look_again;
        Ok(())
    }

    /// What the leader does at once with a task that `apply` returned.
    fn take(&mut self, task: &Task) {
        match task {
            Task::Send(attempt) => {
                self.check_door(*attempt);
                let flight = Flight {
                    terms: self.call(attempt.call).unwrap().terms,
                    boundary: self.head(attempt.call.agent).boundary,
                    evidence: None,
                };
                let twice = self.flights.insert(*attempt, flight);
                assert_eq!(twice, None, "{attempt:?} is to be sent twice");
            }
            Task::Stop(attempt) => {
                if let Some(flight) = self.flights.get_mut(attempt) {
                    flight.evidence.get_or_insert(Evidence::Failed {
                        cost: Money::ZERO,
                        pause: Millis(0),
                    });
                }
            }
            Task::Step(_) | Task::Claim(_) | Task::Wake(..) => {}
        }
    }

    pub(crate) fn make(&mut self, it: Move) {
        match it {
            Move::Run(agent) => self.begin(agent),
            Move::Save(agent) => {
                let step = self.running.remove(&agent).unwrap();
                self.offer(Record::Step(step));
            }
            Move::Claim(attempt) => {
                let gateway = self.gateway;
                self.offer(Record::Claim { attempt, gateway });
            }
            Move::Submit(attempt, deed) => self.submit(attempt, deed),
            Move::Settle(attempt) => {
                let evidence = self.flights.remove(&attempt).unwrap().evidence.unwrap();
                self.offer(Record::Settle { attempt, evidence });
            }
            Move::Thaw(attempt) => {
                let flight = self.frozen.remove(&attempt).unwrap();
                if let Some(evidence) = flight.evidence {
                    self.offer(Record::Settle { attempt, evidence });
                }
            }
            Move::Recover(attempt) => self.offer(Record::Settle {
                attempt,
                evidence: Evidence::Lost,
            }),
            Move::LookUp(attempt) => {
                let evidence = self.provider.look_up(attempt);
                self.offer(Record::Settle { attempt, evidence });
            }
            Move::Answer(question) => self.offer_command(Command::Answer {
                question,
                text: b"yes".to_vec(),
            }),
            Move::Decide(call, verdict) => self.offer_decision(call, verdict),
            Move::Tick => {
                self.time = self.time.max(self.next_due().unwrap_or(self.time));
                self.offer(Record::Tick);
            }
            Move::Resume(agent) => self.offer_change(agent, AgentChange::Resume),
            Move::Lift(agent) => self.offer_change(agent, AgentChange::Limit(Limits::NONE)),
            Move::Unpause(id) => self.offer_command(Command::Boundary {
                id,
                change: BoundaryChange::Resume,
            }),
            Move::Crash
            | Move::Freeze
            | Move::Repeat
            | Move::Throw(_)
            | Move::Kill(_)
            | Move::EndTurn(_)
            | Move::End(_)
            | Move::Hold(_) => self.harm(it),
        }
    }

    fn begin(&mut self, agent: AgentRef) {
        match self.run(agent) {
            Next::Nothing => {}
            Next::Step(step) => {
                self.running.insert(agent, step);
            }
            Next::Outdated(turn, step) => {
                self.offer_stuck(agent, (turn, step), StuckCause::Outdated);
            }
        }
    }

    fn harm(&mut self, it: Move) {
        match it {
            Move::Throw(agent) => {
                let mut step = self.running.remove(&agent).unwrap();
                step.result = StepResult::Failed("oh no".to_owned());
                self.offer(Record::Step(step));
            }
            Move::Kill(agent) => {
                let Step { turn, step, .. } = self.running.remove(&agent).unwrap();
                self.offer_stuck(agent, (turn, step), StuckCause::Crashed);
            }
            Move::Crash => {
                self.new_leader();
                self.flights.clear();
            }
            Move::Freeze => {
                self.new_leader();
                self.frozen.append(&mut self.flights);
            }
            Move::Repeat => {
                if let Some(record) = self.last.clone() {
                    self.offer(record);
                }
            }
            Move::EndTurn(agent) => {
                let (turn, _) = self.head(agent).next_step();
                self.offer_change(agent, AgentChange::EndTurn(turn));
            }
            Move::End(agent) => self.offer_change(agent, AgentChange::End),
            Move::Hold(agent) => self.offer_change(agent, AgentChange::Hold),
            quiet => unreachable!("{quiet:?} does no harm"),
        }
    }

    fn offer_stuck(
        &mut self,
        agent: AgentRef,
        (turn, step): (TurnNumber, StepNumber),
        cause: StuckCause,
    ) {
        self.offer(Record::Stuck {
            agent,
            turn,
            step,
            cause,
        });
    }

    /// Proposes a record that may come too late.
    fn offer(&mut self, record: Record) {
        let _ = self.apply(record);
    }

    fn offer_change(&mut self, agent: AgentRef, change: AgentChange) {
        self.offer_command(Command::Agent { agent, change });
    }

    fn offer_command(&mut self, command: Command) {
        self.offer(self.commanded(command));
    }

    fn new_leader(&mut self) {
        self.running.clear();
        self.gateway.0 += 1;
    }

    fn submit(&mut self, attempt: Attempt, deed: Deed) {
        let flight = self.flight(attempt).clone();
        let evidence = self
            .provider
            .submit(attempt, flight.boundary, flight.terms, deed);
        self.flight(attempt).evidence = Some(evidence);
    }

    fn flight(&mut self, attempt: Attempt) -> &mut Flight {
        let frozen = self.frozen.get_mut(&attempt);
        frozen.or(self.flights.get_mut(&attempt)).unwrap()
    }

    /// Whether no boundary around an agent is stopped.
    pub(crate) fn is_running(&self, agent: AgentRef) -> bool {
        let levels = levels(&self.state, Place::Agent(agent));
        levels.into_iter().all(|level| match level {
            Place::Boundary(id) => self.boundary(id).life == Life::Running,
            Place::Agent(_) => true,
        })
    }

    pub(crate) fn next_due(&self) -> Option<Time> {
        tasks(&self.state).find_map(|task| match task.unwrap() {
            Task::Wake(time, _) => Some(time),
            _ => None,
        })
    }

    pub(crate) fn call(&self, name: CallName) -> Option<&Call> {
        match self
            .state
            .get(&Key::Agent(name.agent, Part::Call(name.effect)))
        {
            Some(Row::Call(call)) => Some(call),
            _ => None,
        }
    }

    pub(crate) fn head(&self, agent: AgentRef) -> &Agent {
        match self.state.get(&Key::Agent(agent, Part::Head)) {
            Some(Row::Agent(head)) => head,
            other => panic!("{agent}: {other:?}"),
        }
    }

    pub(crate) fn living(&self) -> Vec<AgentRef> {
        let addresses = self.state.iter().filter_map(|(key, row)| match (key, row) {
            (Key::Address(id), Row::Birth(birth)) => Some(AgentRef {
                id: *id,
                birth: *birth,
            }),
            _ => None,
        });
        addresses.collect()
    }

    /// Runs the agent's turn again from its start, compares each step with what was saved, and then
    /// runs the next one.
    pub(crate) fn run(&self, agent: AgentRef) -> Next<Step> {
        let seed = Seed([u8::try_from(self.time.0 % 251).unwrap(); 32]);
        let Run { past, next } = match next_run(&self.state, agent, self.time, seed).unwrap() {
            Next::Nothing => return Next::Nothing,
            Next::Step(run) => run,
            Next::Outdated(turn, step) => return Next::Outdated(turn, step),
        };
        let mut inputs = Vec::new();
        for (input, saved) in past {
            inputs.push(input);
            let result = (self.script)(&inputs);
            assert_eq!(
                digest(&inputs, &result),
                saved,
                "4: the turn runs differently"
            );
        }
        let (turn, step, given) = (next.turn, next.step, next.given.clone());
        let events = u32::try_from(next.events.len()).unwrap();
        inputs.push(next);
        let result = (self.script)(&inputs);
        Next::Step(Step {
            agent,
            turn,
            step,
            given,
            events,
            ran: Micros(1_000),
            digest: digest(&inputs, &result),
            result,
        })
    }

    /// What leaves goes through a tool that its agent has.
    fn check_door(&self, attempt: Attempt) {
        let request = self.request(attempt.call);
        let agent = attempt.call.agent;
        let found = find_tool(&self.state, agent, &request.address, Some(&request.tool));
        let tool = found.unwrap().expect("10: the agent has the tool").tool;
        let terms = self.call(attempt.call).unwrap().terms;
        let allowed = tool.terms(&Less::default(), self.time).unwrap().0;
        assert!(terms.sending <= allowed.sending, "10: too often");
        assert!(terms.worst <= allowed.worst, "10: too much money");
        assert!(terms.room <= allowed.room, "10: too long an answer");
        if tool.ask_first {
            self.check_yes(attempt.call);
        }
    }

    /// The provider never charged more than the kernel counts, at any level.
    fn check_ledger(&self) {
        let mut charged: BTreeMap<_, Money> = BTreeMap::new();
        for (attempt, entry) in &self.provider.ledger {
            let places = [
                Place::Agent(attempt.call.agent),
                Place::Boundary(entry.boundary),
            ];
            // It may have been deleted, and its costs count around it.
            let mut places = places.into_iter();
            let Some(place) = places.find(|place| self.budget(*place).is_some()) else {
                continue;
            };
            for level in levels(&self.state, place) {
                let sum = charged.entry(level).or_insert(Money::ZERO);
                *sum = sum.plus(entry.charged);
            }
        }
        for (level, charged) in charged {
            let [_, _, all] = self.budget(level).unwrap().spending;
            assert!(
                charged <= all.spent.plus(all.held),
                "4: {level} was charged {charged:?} and counts {all:?}"
            );
        }
    }

    /// None if the place is gone.
    pub(crate) fn budget(&self, place: Place) -> Option<&Budget> {
        let key = match place {
            Place::Boundary(id) => Key::Boundary(id, Section::Head),
            Place::Agent(agent) => Key::Agent(agent, Part::Head),
        };
        match self.state.get(&key) {
            Some(Row::Boundary(boundary)) => Some(&boundary.budget),
            Some(Row::Agent(agent)) => Some(&agent.budget),
            _ => None,
        }
    }

    /// Checks a world in which nothing is left to happen.
    pub(crate) fn check_end(&self) {
        assert!(
            tasks(&self.state).next().is_none(),
            "something is left to do"
        );
        assert!(self.flights.is_empty() && self.frozen.is_empty());
        for (key, row) in &self.state {
            let budget = match row {
                Row::Boundary(boundary) => &boundary.budget,
                Row::Agent(agent) => &agent.budget,
                _ => continue,
            };
            for tally in budget.spending {
                assert_eq!(tally.held, Money::ZERO, "{key:?} never got it back");
            }
        }
        for agent in self.living() {
            let head = self.head(agent);
            assert_eq!(head.stage, Stage::Idle, "{agent} is stuck");
            assert_eq!(head.inbox.events, 0, "{agent} has work left");
            assert_eq!((head.waits, head.calls, head.owed), (0, 0, 0));
        }
    }
}

pub(crate) fn digest(inputs: &[Input], result: &StepResult) -> Digest {
    let mut digest = [0; 32];
    digest[..8].copy_from_slice(&hash(&(inputs, result)).to_be_bytes());
    Digest(digest)
}
