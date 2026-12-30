//! Worlds in which a test says what each step does, for the rules that need an exact course.

use colossal_core::testing::expect_step;
use colossal_core::{
    Agent, AgentRef, Attempt, Boundary, BoundaryId, CallName, Command, Digest, Effect, EffectId,
    Entry, Error, Event, Evidence, Failure, Input, Key, Limits, Micros, Millis, Money, Outcome,
    Part, Record, RecordNumber, Refusal, Row, Section, Seed, Step, StepNumber, StepResult, Task,
    Time, TurnNumber, next_input, tasks,
};

use crate::scripts::{booker, done, name, world};
use crate::state::{State, apply};
use crate::world::World;

/// A world with one agent, whose name is 1 and which has a message.
pub(crate) fn one_agent(limits: Limits) -> World {
    world(booker, limits).with_agent(1, "hello")
}

impl World {
    pub(crate) fn agent(&self, id: u64) -> AgentRef {
        let is_it = |agent: &AgentRef| self.head(*agent).name == name(id);
        self.living().into_iter().find(is_it).unwrap()
    }

    /// What the next step of an agent would be given.
    pub(crate) fn input(&self, id: u64) -> Input {
        let seed = Seed([0; 32]);
        expect_step(next_input(&self.state, self.agent(id), self.time, seed))
    }

    /// What `result` would be saved as, if the agent's next step gave it.
    pub(crate) fn step(&self, id: u64, result: StepResult) -> Step {
        step_of(self.input(id), result)
    }

    /// Applies a record without the checks of the bench, for limits that a person sets below what is
    /// in use already, and for worlds too large to check each time.
    pub(crate) fn apply_unchecked(&mut self, record: Record) {
        self.try_unchecked(record).unwrap();
    }

    pub(crate) fn try_unchecked(&mut self, record: Record) -> Result<(), Refusal> {
        let entry = Entry {
            number: RecordNumber(self.records + 1),
            time: self.time,
            record,
        };
        match apply(&mut self.state, entry) {
            Ok(_) => {
                self.records += 1;
                Ok(())
            }
            Err(Error::Refused(refusal)) => Err(refusal),
            Err(error) => panic!("{error}"),
        }
    }

    pub(crate) fn does(&mut self, id: u64, result: StepResult) {
        let step = self.step(id, result);
        self.apply(Record::Step(step)).unwrap();
    }

    pub(crate) fn opens(&mut self, id: u64, effects: Vec<Effect>) {
        self.does(id, StepResult::Open(effects));
    }

    pub(crate) fn finishes(&mut self, id: u64, effects: Vec<Effect>) {
        self.does(id, done(effects));
    }

    pub(crate) fn passes(&mut self, time: Millis) {
        self.time = self.time.after(time);
        self.apply(Record::Tick).unwrap();
    }

    pub(crate) fn settle(&mut self, attempt: Attempt, evidence: Evidence) -> Result<(), Refusal> {
        self.apply(Record::Settle { attempt, evidence })
    }

    pub(crate) fn has_task(&self, wanted: &Task) -> bool {
        tasks(&self.state).any(|task| task.unwrap() == *wanted)
    }

    pub(crate) fn by_id(&self, id: u64) -> &Agent {
        self.head(self.agent(id))
    }

    pub(crate) fn boundary(&self, id: BoundaryId) -> &Boundary {
        match self.state.get(&Key::Boundary(id, Section::Head)) {
            Some(Row::Boundary(boundary)) => boundary,
            other => panic!("{id}: {other:?}"),
        }
    }

    pub(crate) fn failure(&self, id: u64, turn: u64) -> Option<&Failure> {
        let part = Part::Failure(TurnNumber(turn));
        match self.state.get(&Key::Agent(self.agent(id), part)) {
            Some(Row::Failure(failure)) => Some(failure),
            _ => None,
        }
    }

    /// People answer all questions.
    pub(crate) fn answer_all(&mut self) {
        let questions: Vec<_> = self
            .state
            .keys()
            .filter_map(|key| match key {
                Key::Agent(agent, Part::Question(effect)) => Some(CallName {
                    agent: *agent,
                    effect: *effect,
                }),
                _ => None,
            })
            .collect();
        for question in questions {
            let text = b"yes".to_vec();
            self.command(Command::Answer { question, text }).unwrap();
        }
    }

    /// The number of rows of this kind.
    pub(crate) fn count(&self, is_wanted: fn(&Part) -> bool) -> usize {
        let parts = self.state.keys().filter_map(|key| match key {
            Key::Agent(_, part) => Some(part),
            _ => None,
        });
        parts.filter(|part| is_wanted(part)).count()
    }
}

pub(crate) fn step_of(input: Input, result: StepResult) -> Step {
    Step {
        agent: input.agent,
        turn: input.turn,
        step: input.step,
        given: input.given,
        events: u32::try_from(input.events.len()).unwrap(),
        ran: Micros(1_000),
        digest: Digest([0; 32]),
        result,
    }
}

/// The first attempt of the call that this effect made.
pub(crate) fn attempt(world: &World, id: u64, turn: u64, step: u32, place: u16) -> Attempt {
    Attempt {
        call: CallName {
            agent: world.agent(id),
            effect: EffectId {
                turn: TurnNumber(turn),
                step: StepNumber(step),
                place,
            },
        },
        number: 1,
    }
}

pub(crate) fn again(attempt: Attempt) -> Attempt {
    Attempt {
        number: attempt.number + 1,
        ..attempt
    }
}

pub(crate) fn answered(cost: u64) -> Evidence {
    Evidence::Answered {
        answer: b"yes".to_vec(),
        cost: Money(cost),
    }
}

pub(crate) fn failed(cost: u64) -> Evidence {
    Evidence::Failed {
        cost: Money(cost),
        pause: Millis(0),
    }
}

/// How the waits ended that these events tell about.
pub(crate) fn outcomes(input: &Input) -> Vec<Outcome> {
    let ends = input.events.iter().filter_map(|event| match event {
        Event::Resolved { outcome, .. } => Some(outcome.clone()),
        Event::Message(_) | Event::Returned { .. } => None,
    });
    ends.collect()
}

pub(crate) fn timer(world: &World, tag: &str, minutes: u64) -> Effect {
    Effect::Timer {
        tag: tag.into(),
        at: Time(world.time.0 + minutes * 60_000),
    }
}

pub(crate) fn set(name: &str, value: &str) -> Effect {
    Effect::Set {
        name: name.into(),
        value: value.into(),
    }
}

pub(crate) fn append(list: &str, item: &str) -> Effect {
    Effect::Append {
        list: list.into(),
        item: item.into(),
    }
}

/// Everything but the time of the last record, which any record moves on.
pub(crate) fn without_clock(state: &State) -> State {
    let mut state = state.clone();
    state.remove(&Key::Clock);
    state
}
