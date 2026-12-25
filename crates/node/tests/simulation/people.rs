//! People outside, who ask any machine for things and ask again until they hear what came of it.

use std::collections::BTreeMap;

use colossal_core::testing::scripts::{HOME, ROOM, TOP};
use colossal_core::testing::{ADDRESSES, Dice, Provider};
use colossal_core::{
    AgentId, AgentRef, Attempt, CallName, CallState, Caller, CodeVersion, Digest, HoldCause, Key,
    Limits, Money, NewAgent, Part, Record, RecordNumber, Request, RequestId, Row, Stage, Time,
    WaitOn,
};
use colossal_node::{Answer, Asker, Node, NodeId, Submission};

use crate::truth::Truth;

/// Limits so tight that everything runs out now and then.
const TIGHT: Limits = Limits {
    day: Money(200),
    month: Money(500),
    all: Money(2_000),
    agents: 8,
    bytes: 20_000,
};

#[derive(Default)]
pub(crate) struct People {
    askers: u64,
    requests: u64,
    /// The questions that wait for an answer, with the machine that has them.
    open: BTreeMap<Asker, (NodeId, Question)>,
    /// What has to be asked again.
    again: Vec<Record>,
    /// What has to be there before anything else, the last first.
    first: Vec<Record>,
}

enum Question {
    Submit(Box<Record>),
    /// It has to show at least the records through this one.
    Read(RecordNumber),
}

impl People {
    /// The boundaries come first. Without them there are no agents.
    pub(crate) fn begin(&mut self, dice: &mut Dice) {
        let tight = dice.roll(2) == 0;
        let boundaries = [
            (TOP, None, Limits::NONE),
            (HOME, Some(TOP), if tight { TIGHT } else { Limits::NONE }),
            (ROOM, Some(HOME), Limits::NONE),
        ];
        for (id, parent, limits) in boundaries.into_iter().rev() {
            self.first.push(Record::MakeBoundary { id, parent, limits });
        }
    }

    pub(crate) fn have_begun(&self) -> bool {
        self.first.is_empty() && self.are_done()
    }

    /// The next of the first things, once the one before is there.
    pub(crate) fn begin_next(&mut self) -> Option<Record> {
        self.are_done().then(|| self.first.pop())?
    }

    /// Asks for room for whatever still waits for some.
    pub(crate) fn raise_limits(&mut self) {
        let (id, limits) = (HOME, Limits::NONE);
        self.again.push(Record::SetLimits { id, limits });
    }

    /// Whether nobody waits for anything.
    pub(crate) fn are_done(&self) -> bool {
        self.open.is_empty() && self.again.is_empty()
    }

    /// Asks this machine for whatever has to be asked again, in the order in which it came up.
    pub(crate) fn ask_again(&mut self, machine: NodeId, node: &mut Node) {
        for record in std::mem::take(&mut self.again) {
            self.submit(machine, node, record);
        }
    }

    pub(crate) fn submit(&mut self, machine: NodeId, node: &mut Node, record: Record) {
        let asker = self.open(machine, Question::Submit(Box::new(record.clone())));
        node.submit(asker, Submission::try_from(record).unwrap());
    }

    pub(crate) fn read(&mut self, machine: NodeId, node: &mut Node, truth: &Truth) {
        let asker = self.open(machine, Question::Read(truth.last()));
        node.read(asker);
    }

    fn open(&mut self, machine: NodeId, question: Question) -> Asker {
        self.askers += 1;
        let asker = Asker(self.askers);
        self.open.insert(asker, (machine, question));
        asker
    }

    /// The machine is gone, and with it the questions that it had.
    pub(crate) fn hang_up(&mut self, machine: NodeId) {
        let is_its = |_: &Asker, (at, _): &mut (NodeId, Question)| *at == machine;
        for (_, (_, question)) in self.open.extract_if(.., is_its) {
            if let Question::Submit(record) = question {
                self.again.push(*record);
            }
        }
    }

    pub(crate) fn hear(&mut self, asker: Asker, answer: Answer, node: &Node, truth: &Truth) {
        let (_, question) = self.open.remove(&asker).expect("one answer to a question");
        let record = match question {
            Question::Read(floor) => {
                assert!(matches!(answer, Answer::Current | Answer::AskAgain));
                let is_new = node.applied() >= floor;
                assert!(
                    answer == Answer::AskAgain || is_new,
                    "an old state was read"
                );
                return;
            }
            Question::Submit(record) => *record,
        };
        match answer {
            Answer::Done(number) => {
                let (entry, result) = truth.entry(number);
                assert_eq!((&entry.record, result), (&record, &Ok(())));
            }
            Answer::Refused(refusal) => truth.check_refused(&record, refusal),
            Answer::Busy | Answer::AskAgain => self.again.push(record),
            Answer::Current => panic!("nobody asked to read"),
        }
    }

    /// Something new that someone wants.
    pub(crate) fn wish(&mut self, now: Time, truth: &Truth, dice: &mut Dice) -> Option<Record> {
        if dice.roll(4) == 0 {
            return meddle(truth, dice);
        }
        self.requests += 1;
        let mut digest = [0; 32];
        digest[..8].copy_from_slice(&self.requests.to_be_bytes());
        let request = Request {
            caller: Caller(1),
            id: RequestId {
                made: now,
                nonce: self.requests,
            },
            digest: Digest(digest),
        };
        let text = format!("from outside {}", self.requests).into_bytes();
        let id = AgentId(dice.roll(ADDRESSES).into());
        Some(if dice.roll(3) == 0 {
            let new = NewAgent {
                id,
                boundary: HOME,
                code: CodeVersion(1),
                text,
            };
            Record::MakeAgent { request, new }
        } else {
            let to = id;
            Record::Message { request, to, text }
        })
    }
}

/// What a person may do to an agent at any time.
fn meddle(truth: &Truth, dice: &mut Dice) -> Option<Record> {
    let state = truth.state();
    let agents: Vec<_> = state
        .iter()
        .filter_map(|(key, row)| match (key, row) {
            (Key::Agent(agent, Part::Head), Row::Agent(head)) => {
                Some((*agent, head.next_step().0, head.stage))
            }
            _ => None,
        })
        .collect();
    if agents.is_empty() {
        return None;
    }
    let (agent, turn, stage) = agents[usize::try_from(dice.roll(agents.len() as u64)).unwrap()];
    Some(match dice.roll(24) {
        0 => Record::End { agent },
        1..6 => {
            let cause = HoldCause::ByPerson;
            Record::Hold { agent, cause }
        }
        6..12 => Record::Upgrade {
            agent,
            code: CodeVersion(1 + dice.roll(3)),
        },
        _ if matches!(stage, Stage::Ended) => return None,
        _ => Record::EndTurn { agent, turn },
    })
}

/// What agents and calls wait for a person to do.
pub(crate) fn chores(truth: &Truth, provider: &Provider) -> Vec<Record> {
    let state = truth.state();
    let chores = state.iter().filter_map(|(key, row)| {
        let Key::Agent(agent, part) = key else {
            return None;
        };
        chore(*agent, part, row, provider)
    });
    chores.collect()
}

fn chore(agent: AgentRef, part: &Part, row: &Row, provider: &Provider) -> Option<Record> {
    match (part, row) {
        (Part::Head, Row::Agent(head)) if head.held.is_some() => Some(Record::Resume { agent }),
        (Part::Wait(effect), Row::Wait(wait)) if matches!(wait.on, WaitOn::Person(_)) => {
            let effect = *effect;
            let question = CallName { agent, effect };
            let text = b"yes".to_vec();
            Some(Record::Answer { question, text })
        }
        (Part::Call(effect), Row::Call(call))
            if matches!(call.state, CallState::Unknown { .. }) =>
        {
            let attempt = Attempt {
                call: CallName {
                    agent,
                    effect: *effect,
                },
                number: call.attempt,
            };
            let evidence = provider.look_up(attempt);
            Some(Record::Settle { attempt, evidence })
        }
        _ => None,
    }
}
