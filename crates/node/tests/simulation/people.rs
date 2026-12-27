//! People outside, who ask any machine for things and ask again until they hear what came of it.

use std::collections::BTreeMap;
use std::num::NonZeroU64;

use colossal_core::testing::scripts::{
    PROGRAM, PROVIDER, TOP, build, groundwork_in, name, provider, put_program,
};
use colossal_core::testing::{
    Dice, NAMES, Provider, State, about, any_setup, crowded, levels, people,
};
use colossal_core::{
    AgentChange, AgentRef, Attempt, BoundaryChange, BoundaryId, CallName, CallState, Caller,
    CodeVersion, Command, Decision, Digest, Door, Key, Life, Limits, Lock, Millis, Money, Name,
    NewAgent, Part, Person, Place, Record, RecordNumber, Request, RequestId, Right, Row, Section,
    Sending, Stage, Time, Tool, Verdict, WaitOn, offered_tool,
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
    steps: NonZeroU64::new(20).unwrap(),
};

#[derive(Default)]
pub(crate) struct People {
    askers: u64,
    requests: u64,
    /// The questions that wait for an answer, with the machine that has them.
    open: BTreeMap<Asker, (NodeId, Question)>,
    /// What has to be asked again.
    again: Vec<Submission>,
    is_tight: bool,
    /// How much was asked for of what has to be there before anything else.
    laid: usize,
    /// The boundaries that it made: one in the outermost, and one in that.
    boundaries: Vec<BoundaryId>,
}

/// What someone wants.
pub(crate) struct Wish {
    pub(crate) caller: Caller,
    pub(crate) command: Command,
}

impl From<Command> for Wish {
    /// Of the first person, who comes before all others.
    fn from(command: Command) -> Self {
        let caller = Caller::FIRST;
        Self { caller, command }
    }
}

enum Question {
    Submit(Box<Submission>),
    /// It has to show at least the records through this one.
    Read(RecordNumber),
}

impl People {
    /// Agents need boundaries, tools and programs.
    pub(crate) fn begin(&mut self, dice: &mut Dice) {
        self.is_tight = dice.roll(2) == 0;
    }

    pub(crate) fn have_begun(&self) -> bool {
        self.groundwork().is_none() && self.are_done()
    }

    /// The next of the first things, once the one before is there.
    pub(crate) fn begin_next(&mut self) -> Option<Command> {
        let command = self.are_done().then(|| self.groundwork())??;
        self.laid += 1;
        Some(command)
    }

    fn groundwork(&self) -> Option<Command> {
        let limits = if self.is_tight { TIGHT } else { Limits::NONE };
        let all = groundwork_in(limits, self.boundary(0), self.boundary(1));
        all.into_iter().nth(self.laid)
    }

    /// One that the groundwork made, or the outermost before that.
    fn boundary(&self, index: usize) -> BoundaryId {
        self.boundaries.get(index).copied().unwrap_or(TOP)
    }

    /// Asks for room for whatever still waits for some.
    pub(crate) fn raise_limits(&mut self, now: Time) {
        let change = BoundaryChange::Limit(Limits::NONE);
        let id = self.boundary(0);
        let submission = self.word(Command::Boundary { id, change }.into(), now);
        self.again.push(submission);
    }

    /// Whether nobody waits for anything.
    pub(crate) fn are_done(&self) -> bool {
        self.open.is_empty() && self.again.is_empty()
    }

    /// Asks this machine for whatever has to be asked again, in the order in which it came up.
    pub(crate) fn ask_again(&mut self, machine: NodeId, node: &mut Node) {
        for submission in std::mem::take(&mut self.again) {
            self.submit(machine, node, submission);
        }
    }

    /// Asks this machine for something new.
    pub(crate) fn ask(&mut self, machine: NodeId, node: &mut Node, wish: Wish, now: Time) {
        let submission = self.word(wish, now);
        self.submit(machine, node, submission);
    }

    fn word(&mut self, Wish { caller, command }: Wish, now: Time) -> Submission {
        self.requests += 1;
        let mut digest = [0; 32];
        digest[..8].copy_from_slice(&self.requests.to_be_bytes());
        let request = Request {
            caller,
            id: RequestId {
                made: now,
                nonce: self.requests,
            },
            digest: Digest(digest),
        };
        Submission { request, command }
    }

    fn submit(&mut self, machine: NodeId, node: &mut Node, submission: Submission) {
        let asker = self.open(machine, Question::Submit(Box::new(submission.clone())));
        node.submit(asker, submission);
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
            if let Question::Submit(submission) = question {
                self.again.push(*submission);
            }
        }
    }

    pub(crate) fn hear(&mut self, asker: Asker, answer: Answer, node: &Node, truth: &Truth) {
        let (_, question) = self.open.remove(&asker).expect("one answer to a question");
        let submission = match question {
            Question::Read(floor) => {
                assert!(matches!(answer, Answer::Current | Answer::AskAgain));
                let is_new = node.applied() >= floor;
                assert!(
                    answer == Answer::AskAgain || is_new,
                    "an old state was read"
                );
                return;
            }
            Question::Submit(submission) => *submission,
        };
        match answer {
            Answer::Done(number) => {
                let (entry, result) = truth.entry(number);
                let Submission { request, command } = submission;
                if matches!(command, Command::MakeBoundary { .. }) {
                    self.boundaries.push(BoundaryId::made_by(number, 0));
                }
                let record = Record::Outside { request, command };
                assert_eq!((&entry.record, result), (&record, &Ok(())));
            }
            Answer::Refused(refusal) => truth.check_refused(submission, refusal),
            Answer::Busy | Answer::Full | Answer::AskAgain => self.again.push(submission),
            Answer::Current => panic!("nobody asked to read"),
        }
    }

    /// Something new that someone wants, who may not be allowed to have it.
    pub(crate) fn wish(&self, truth: &Truth, dice: &mut Dice) -> Option<Wish> {
        let command = self.new_command(truth, dice)?;
        if dice.roll(8) > 0 {
            return Some(truth.wish_of_someone(command));
        }
        let state = truth.state();
        let all: Vec<_> = people(&state).map(|(caller, _)| caller).collect();
        let caller = dice.pick(&all);
        Some(Wish { caller, command })
    }

    fn new_command(&self, truth: &Truth, dice: &mut Dice) -> Option<Command> {
        let mut text = format!("from outside {}", self.requests);
        let agents = agents(&truth.state());
        if !agents.is_empty() {
            text = format!("{text} about {}", about(dice.pick(&agents).id));
        }
        let text = text.into_bytes();
        let agent = name(dice.roll(NAMES));
        let setup = any_setup(dice);
        let program = setup.program.clone();
        let boundary = self.boundary(dice.pick(&[0, 0, 1]));
        let name = dice.pick(&[PROVIDER, "other"]).into();
        Some(match dice.roll(35) {
            32.. => about_people(truth, boundary, dice),
            0..8 => return meddle(truth, program, dice),
            8..14 => Command::MakeAgent {
                boundary,
                new: NewAgent {
                    name: agent,
                    setup,
                    text,
                },
            },
            14 => Command::PutProgram {
                boundary: dice.pick(&[TOP, boundary]),
                name: program,
                build: build(0),
                text,
            },
            15 => Command::RemoveProgram {
                boundary,
                name: program,
            },
            19 => Command::UseVersion {
                boundary: dice.pick(&[TOP, boundary]),
                name: program,
                code: dice.pick(&versions(&truth.state())),
            },
            16 => Command::PutTool {
                boundary: dice.pick(&[TOP, boundary]),
                name,
                tool: Tool {
                    sending: dice.pick(&[Sending::Repeat, Sending::Repeat, Sending::Once]),
                    ask_first: dice.roll(3) == 0,
                    ..provider()
                },
            },
            17 => Command::RemoveTool { boundary, name },
            18 => Command::Boundary {
                id: boundary,
                change: change_boundary(&truth.state(), boundary, dice),
            },
            _ => Command::Message {
                boundary,
                name: agent,
                text,
                otherwise_make: (dice.roll(3) == 0).then_some(setup),
            },
        })
    }
}

/// People come and go, and are put in charge now and then.
fn about_people(truth: &Truth, boundary: BoundaryId, dice: &mut Dice) -> Command {
    let state = truth.state();
    let (callers, all): (Vec<_>, Vec<_>) = people(&state)
        .map(|(caller, person)| (caller, person.rights.len() == Right::ALL.len()))
        .unzip();
    let in_charge = callers
        .iter()
        .zip(all)
        .filter(|(caller, all)| caller.home == boundary && *all);
    let in_charge: Vec<_> = in_charge.map(|(caller, _)| caller.number).collect();
    match dice.roll(8) {
        0 => Command::RemovePerson {
            person: dice.pick(&callers),
        },
        1 => Command::Look { boundary },
        2..5 => {
            let id = boundary;
            let change = |change| Command::Boundary { id, change };
            match (in_charge.as_slice(), borrower(&state, boundary)) {
                ([_, _, ..], Some(agent)) => own_program(&state, boundary, agent),
                ([one, two, ..], None) => change(BoundaryChange::Entrust([*one, *two])),
                _ => change(BoundaryChange::Show),
            }
        }
        _ => {
            let rights = if dice.roll(2) == 0 {
                Right::ALL.into()
            } else {
                [dice.pick(&Right::ALL)].into()
            };
            let name = "someone".into();
            let key = Digest([1; 32]);
            let person = Person { name, key, rights };
            Command::AddPerson { boundary, person }
        }
    }
}

/// An agent inside that runs a program from outside.
fn borrower(state: &State, boundary: BoundaryId) -> Option<AgentRef> {
    state.iter().find_map(|(key, row)| match (key, row) {
        (Key::Agent(agent, Part::Head), Row::Agent(head)) => {
            let around = levels(state, Place::Agent(*agent));
            let is_inside = around.contains(&Place::Boundary(boundary));
            let is_borrower = head.stage != Stage::Ended && head.program.boundary < boundary;
            (is_inside && is_borrower).then_some(*agent)
        }
        _ => None,
    })
}

/// Lets it run a program from inside, which comes first.
fn own_program(state: &State, boundary: BoundaryId, agent: AgentRef) -> Command {
    let name = Name::from(PROGRAM);
    let own = Key::Boundary(boundary, Section::Program(name.clone()));
    if state.contains_key(&own) {
        let change = AgentChange::Program(name);
        Command::Agent { agent, change }
    } else {
        put_program(boundary, PROGRAM)
    }
}

fn change_boundary(state: &State, id: BoundaryId, dice: &mut Dice) -> BoundaryChange {
    let lock = dice.pick(&[Lock::Open, Lock::Shut]);
    let tool = Name::from(dice.pick(&[PROVIDER, "other"]));
    match dice.roll(28) {
        20 | 21 => BoundaryChange::Hand(tool),
        22 => BoundaryChange::TakeBack(tool),
        23 => BoundaryChange::OwnTools(lock),
        24.. => match offered_tool(state, id, &tool) {
            Ok(Ok(line)) => BoundaryChange::Accept { tool, line },
            Ok(Err(_)) | Err(_) => BoundaryChange::Hand(tool),
        },
        0 => BoundaryChange::Delete,
        1..8 => BoundaryChange::Pause,
        8..16 => BoundaryChange::Resume,
        _ => BoundaryChange::Lock {
            door: Door::Among,
            lock,
        },
    }
}

/// All that there are, and one that never was.
fn versions(state: &State) -> Vec<CodeVersion> {
    let versions = state.keys().filter_map(|key| match key {
        Key::Boundary(_, Section::Version(code)) => Some(*code),
        _ => None,
    });
    versions.chain([CodeVersion(0)]).collect()
}

/// Those that live, and those that ended lately.
fn agents(state: &State) -> Vec<AgentRef> {
    let agents = state.keys().filter_map(|key| match key {
        Key::Agent(agent, Part::Head) => Some(*agent),
        _ => None,
    });
    agents.collect()
}

/// What a person may do to an agent at any time.
fn meddle(truth: &Truth, program: Name, dice: &mut Dice) -> Option<Command> {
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
    let change = match dice.roll(24) {
        0 => AgentChange::End,
        1..6 => AgentChange::Hold,
        6..12 => AgentChange::Program(program),
        _ if matches!(stage, Stage::Ended) => return None,
        _ => AgentChange::EndTurn(turn),
    };
    Some(Command::Agent { agent, change })
}

/// What agents and calls wait for a person to do.
pub(crate) fn chores(truth: &Truth, provider: &Provider) -> Vec<Wish> {
    let state = truth.state();
    let chores = state.iter().filter_map(|(key, row)| match (key, row) {
        (Key::Agent(agent, part), row) => chore(&state, (*agent, part), row, provider),
        (Key::Boundary(id, Section::Head), Row::Boundary(boundary))
            if boundary.life == Life::Paused =>
        {
            let change = BoundaryChange::Resume;
            Some(Command::Boundary { id: *id, change })
        }
        _ => None,
    });
    let lift = |agent| Command::Agent {
        agent,
        change: AgentChange::Limit(Limits::NONE),
    };
    let crowded = crowded(&state).into_iter().map(lift);
    let chores = chores.chain(crowded);
    chores
        .map(|command| truth.wish_of_someone(command))
        .collect()
}

fn chore(
    state: &State,
    (agent, part): (AgentRef, &Part),
    row: &Row,
    provider: &Provider,
) -> Option<Command> {
    match (part, row) {
        (Part::Head, Row::Agent(head)) if head.held.is_some() => {
            let change = AgentChange::Resume;
            Some(Command::Agent { agent, change })
        }
        (Part::Wait(effect), Row::Wait(wait)) if wait.on == WaitOn::Person => {
            let effect = *effect;
            let question = CallName { agent, effect };
            let text = b"yes".to_vec();
            Some(Command::Answer { question, text })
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
            Some(Command::Settle { attempt, evidence })
        }
        (Part::Call(effect), Row::Call(call)) if call.state == CallState::Asking => {
            let effect = *effect;
            let Some(Row::Request(request)) = state.get(&Key::Agent(agent, Part::Request(effect)))
            else {
                panic!("a call without a request");
            };
            let lasts = Millis(60_000);
            Some(Command::Decide(Decision {
                call: CallName { agent, effect },
                digest: request.digest(call.terms.worst),
                // Now and then someone says no.
                verdict: match effect.turn.0 % 4 {
                    0 => Verdict::No,
                    _ => Verdict::Yes { lasts },
                },
            }))
        }
        _ => None,
    }
}
