use std::collections::BTreeMap;

use colossal_core::testing::Dice;
use colossal_core::testing::scripts::{
    Script, TOP, begin, booker, build, done, groundwork_in, make, to,
};
use colossal_core::{
    AgentChange, Attempt, BoundaryId, Caller, Command, Digest, Key, Limits, Micros, Money,
    RecordNumber, Refusal, Request, RequestId, Row, Section, Task, tasks,
};
use colossal_store::faults::SimulatedDisk;
use tempfile::TempDir;

use super::*;
use crate::action::Errand;
use crate::newcomer::Life;

mod bounds;
mod copies;
mod evidence;
mod fitness;
mod kept;
mod newcomers;
mod past;
mod restored;

// What the groundwork makes. The first entry of the log is the leader's own.
const HOME: BoundaryId = BoundaryId::made_by(RecordNumber(3), 0);
const ROOM: BoundaryId = BoundaryId::made_by(RecordNumber(4), 0);

const NOW: Time = Time(1_798_329_540_000);
const DAY: u64 = 24 * 60 * 60 * 1_000;

const ANSWERED: Evidence = Evidence::Answered {
    answer: Vec::new(),
    cost: Money(1),
};

/// Text that takes up as much in the log as it is long, unlike zeros.
fn noise(bytes: usize) -> Vec<u8> {
    let mut dice = Dice(1);
    let words = (0..bytes.div_ceil(8)).flat_map(|_| dice.roll(u64::MAX).to_le_bytes());
    words.take(bytes).collect()
}

/// Machines on a perfect network, with whatever they want from their caller.
#[derive(Default)]
struct Machines {
    nodes: BTreeMap<NodeId, (Node, TempDir)>,
    answers: Vec<(Asker, Answer)>,
    settled: Vec<(NodeId, RequestId)>,
    /// What isn't done for them.
    wanted: Vec<(NodeId, Action)>,
    askers: u64,
    /// Where the state of those is that began again on an empty disk.
    disks: BTreeMap<NodeId, SimulatedDisk>,
}

/// How long machines of a test may talk before it has failed. Each round can take a sync.
const MOST_ROUNDS: usize = 1_000;

impl Machines {
    /// The first of so many leads.
    fn new(count: u16) -> Self {
        let directories = (1..=count).map(|id| (NodeId(id), TempDir::new().unwrap()));
        Self::on(directories.collect())
    }

    /// The same, with what is in their directories.
    fn on(directories: BTreeMap<NodeId, TempDir>) -> Self {
        colossal_log::faults::skip_syncs();
        let members: BTreeSet<_> = directories.keys().copied().collect();
        let count = u16::try_from(members.len()).unwrap();
        let open = |(id, directory): (NodeId, TempDir)| {
            let config = config(id, &members);
            let mut node = Node::open(directory.path(), config).unwrap();
            node.set_time(NOW);
            (id, (node, directory))
        };
        let mut machines = Self {
            nodes: directories.into_iter().map(open).collect(),
            ..Self::default()
        };
        for id in 1..=count {
            machines.node(id).tick();
        }
        machines.settle();
        for _ in 0..30 {
            machines.node(1).tick();
            machines.settle();
        }
        assert_eq!(machines.node(3.min(count)).leader(), Some(NodeId(1)));
        machines
    }

    fn node(&mut self, id: u16) -> &mut Node {
        &mut self.nodes.get_mut(&NodeId(id)).unwrap().0
    }

    /// Goes on until nobody has anything more to say or to write.
    fn settle(&mut self) {
        for _ in 0..MOST_ROUNDS {
            let Some(told) = self.go_on() else {
                return;
            };
            for (from, to, message) in told {
                if let Some((node, _)) = self.nodes.get_mut(&to) {
                    node.receive(from, message);
                }
            }
        }
        panic!("they never stop");
    }

    /// Does what each machine wants done. Returns what they say, or None if all are done.
    fn go_on(&mut self) -> Option<Vec<(NodeId, NodeId, Message)>> {
        let mut told = Vec::new();
        let mut is_done = true;
        for (&id, (node, _)) in &mut self.nodes {
            let mut chores = Vec::from_iter(node.take_batch().unwrap());
            for action in node.take_actions().unwrap() {
                match action {
                    Action::Tell(to, message) => told.push((id, to, message)),
                    Action::Answer(asker, answer) => self.answers.push((asker, answer)),
                    Action::Settled(_, request) => self.settled.push((id, request)),
                    Action::Do(chore) => chores.push(chore),
                    Action::Forget(_) | Action::Claim(_) | Action::Call(_) | Action::Stop(_) => {
                        self.wanted.push((id, action));
                    }
                }
            }
            chores.extend(node.take_batch().unwrap());
            is_done &= chores.is_empty();
            for chore in chores {
                node.did(chore.run());
            }
        }
        (!is_done || !told.is_empty()).then_some(told)
    }

    fn submit(&mut self, to: u16, command: Command) -> Asker {
        self.askers += 1;
        let asker = Asker(self.askers);
        let submission = submission(self.askers, command);
        self.node(to).submit(asker, submission);
        asker
    }

    /// Asks this machine for something, and waits for the answer.
    fn ask(&mut self, to: u16, command: Command) -> Answer {
        let asker = self.submit(to, command);
        self.settle();
        let (heard, answer) = self.answers.pop().unwrap();
        assert_eq!((heard, self.answers.len()), (asker, 0));
        answer
    }

    /// Lets an agent book something, up to the call for that.
    fn begin(&mut self) -> Errand {
        let attempt = self.begin_claim();
        let gateway = self.node(1).name_gateway();
        self.node(1).claim(attempt, gateway);
        self.settle();
        let Some((NodeId(1), Action::Call(errand))) = self.wanted.pop() else {
            panic!("no call to send");
        };
        errand
    }

    /// The same, up to the choice of a gateway.
    fn begin_claim(&mut self) -> Attempt {
        self.run_agent(booker);
        let Some((NodeId(1), Action::Claim(attempt))) = self.wanted.pop() else {
            panic!("no call to claim");
        };
        attempt
    }

    /// Makes the groundwork and an agent with this code, and runs its first step.
    fn run_agent(&mut self, script: Script) {
        for command in groundwork_in(Limits::NONE, HOME, ROOM) {
            assert!(matches!(self.ask(1, command), Answer::Done(_)));
        }
        assert!(matches!(self.ask(1, agent(1)), Answer::Done(_)));
        let job = self.node(1).take_job().unwrap().unwrap();
        let ran = Ran::Step {
            events: 1,
            ran: Micros(1),
            digest: Digest([0; 32]),
            result: script(&[job.run.next]),
            build: build(0),
        };
        self.node(1).ran(job.id, ran);
        self.settle();
    }

    /// Gives the lead to this machine.
    fn hand_over(&mut self, to: u16) {
        let NodeId(leader) = self.node(1).leader().unwrap();
        self.node(leader).log.replica.hand_over(NodeId(to).raft());
        for _ in 0..3 {
            for id in 1..=3 {
                self.node(id).tick();
            }
            self.settle();
        }
        assert_eq!(self.node(1).leader(), Some(NodeId(to)));
    }

    fn message(&mut self, from: u16, word: Word) -> Message {
        let node = self.nodes.get(&NodeId(from));
        let life = node.map_or(Life(0), |(node, _)| node.log.life);
        Message { life, word }
    }

    fn hear(&mut self, from: u16, to: u16, word: Word) {
        let message = self.message(from, word);
        self.node(to).receive(NodeId(from), message);
        self.settle();
    }

    /// Whether the only call is still open, as this machine knows.
    fn has_call(&mut self, id: u16) -> bool {
        tasks(self.node(id).rows()).any(|task| matches!(task.unwrap(), Task::Send(_)))
    }
}

/// The first machine takes a checkpoint whenever it can.
fn config(id: NodeId, members: &BTreeSet<NodeId>) -> Config {
    Config {
        id,
        members: members.clone(),
        memory: Memory {
            changes: 10 << 20,
            cache: 1 << 20,
        },
        log: if id == NodeId(1) { 0 } else { 1 << 20 },
        history: None,
        seed: [7; 32],
    }
}

fn submission(nonce: u64, command: Command) -> Submission {
    let request = Request {
        caller: Caller::FIRST,
        id: RequestId { made: NOW, nonce },
        digest: Digest([0; 32]),
    };
    Submission { request, command }
}

fn agent(id: u64) -> Command {
    make(id, HOME, "book it")
}

#[test]
fn a_machine_alone_is_its_own_majority() {
    let mut machines = Machines::new(1);
    let command = begin();
    assert!(matches!(machines.ask(1, command), Answer::Done(_)));
    machines.node(1).read(Asker(0));
    machines.settle();
    assert_eq!(machines.answers, [(Asker(0), Answer::Current)]);
}

#[test]
fn any_machine_takes_questions_and_the_leaders_answer_comes_back() {
    let mut machines = Machines::new(3);
    let command = begin();
    let Answer::Done(number) = machines.ask(2, command.clone()) else {
        panic!("it was refused");
    };
    let refusal = Answer::Refused(Refusal::HasBegun);
    assert_eq!(machines.ask(3, command), refusal);
    machines.node(2).read(Asker(0));
    machines.settle();
    assert_eq!(machines.answers.pop(), Some((Asker(0), Answer::Current)));
    let rows = machines.node(2).rows();
    assert!(matches!(
        rows.get(&Key::Boundary(TOP, Section::Head)).unwrap(),
        Some(Row::Boundary(_))
    ));
    assert!(number > RecordNumber(0));
}

#[test]
fn whoever_waits_for_a_reply_hears_on_any_machine_that_it_is_there() {
    let mut machines = Machines::new(3);
    machines.run_agent(|_| done(Vec::new()));
    let id = RequestId {
        made: NOW,
        nonce: machines.askers,
    };
    for machine in 1..=3 {
        assert!(machines.settled.contains(&(NodeId(machine), id)));
        let reply = colossal_core::reply(machines.node(machine).rows(), Caller::FIRST, id);
        let (_, reply) = reply.unwrap().unwrap();
        assert!(matches!(reply, colossal_core::Reply::Answered(_)));
    }
}

#[test]
fn only_the_machine_of_a_gateway_is_believed_what_became_of_its_call() {
    let mut machines = Machines::new(3);
    let Errand {
        attempt, gateway, ..
    } = machines.begin();
    machines.hand_over(2);
    let gone = Word::Gone(gateway.unwrap());
    let evidence = Word::Evidence {
        attempt,
        evidence: ANSWERED,
    };
    for word in [&gone, &evidence] {
        machines.hear(3, 2, word.clone());
        assert!(machines.has_call(2), "{word:?} from another machine");
    }
    // Nobody has to say so twice: the machine tells the new leader by itself.
    machines.node(1).settled(attempt, ANSWERED);
    machines.settle();
    assert!(!machines.has_call(2));
    assert_eq!(machines.node(1).claimed.unsaved().count(), 0);
}

#[test]
fn a_gateway_that_ended_is_gone_for_the_next_leader() {
    let mut machines = Machines::new(3);
    let errand = machines.begin();
    machines.hand_over(2);
    machines.node(1).gateway_ended(errand.gateway.unwrap());
    machines.settle();
    assert!(machines.has_call(2), "nobody has asked yet");
    for _ in 0..REPEAT {
        machines.node(2).tick();
        machines.settle();
    }
    assert!(!machines.has_call(2));
}

#[test]
fn a_gateway_isnt_gone_while_the_log_lacks_what_it_said() {
    let mut machines = Machines::new(3);
    let errand = machines.begin();
    let gateway = errand.gateway.unwrap();
    machines.hand_over(2);
    let is_gone = machines.message(2, Word::IsGone(gateway));
    let node = machines.node(1);
    node.settled(errand.attempt, ANSWERED);
    // The network loses the message that says so.
    node.take_actions().unwrap();
    node.gateway_ended(gateway);
    node.receive(NodeId(2), is_gone);
    let actions = node.take_actions().unwrap();
    assert!(actions.is_empty(), "{actions:?}");
}

#[test]
fn an_answer_from_anyone_but_the_leader_is_ignored() {
    let mut machines = Machines::new(3);
    machines.submit(2, agent(1));
    let actions = machines.node(2).take_actions().unwrap();
    let word = match &actions[..] {
        [Action::Tell(NodeId(1), message)] => &message.word,
        _ => panic!("not one word to the leader: {actions:?}"),
    };
    let Word::Submit { number, .. } = word else {
        panic!("not a question: {word:?}");
    };
    let reply = Word::Reply {
        number: *number,
        reply: Reply::Done(RecordNumber(1)),
    };
    machines.hear(3, 2, reply.clone());
    machines.hear(9, 2, reply.clone());
    assert_eq!(machines.answers, []);
    machines.hear(1, 2, reply);
    assert_eq!(machines.answers.len(), 1);
}

#[test]
fn a_leader_that_is_too_busy_turns_new_work_away_and_nothing_else() {
    let mut machines = Machines::new(1);
    let errand = machines.begin();
    let agent = errand.attempt.call.agent;
    let large = to(HOME, 1, noise(1 << 20));
    for _ in 0..32 {
        machines.submit(1, large.clone());
    }
    let late = machines.submit(1, large.clone());
    let end = machines.submit(
        1,
        Command::Agent {
            agent,
            change: AgentChange::End,
        },
    );
    let actions = machines.node(1).take_actions().unwrap();
    let is_busy = |action: &Action| matches!(action, Action::Answer(_, Answer::Busy));
    assert_eq!(actions.iter().filter(|it| is_busy(it)).count(), 1);
    let told = actions.into_iter().find(is_busy);
    assert!(matches!(told, Some(Action::Answer(asker, _)) if asker == late));
    machines.settle();
    let ended = machines.answers.iter().find(|(asker, _)| *asker == end);
    assert!(matches!(ended, Some((_, Answer::Done(_)))));
    machines.answers.clear();
    assert_ne!(machines.ask(1, large.clone()), Answer::Busy);
}

#[test]
fn a_node_whose_disk_fails_has_to_be_opened_again() {
    let (directory, disk) = (TempDir::new().unwrap(), SimulatedDisk::default());
    let config = || config(NodeId(1), &[NodeId(1)].into());
    let mut node = Node::open_simulated(directory.path(), &disk, config()).unwrap();
    let mut go_on = || -> Result<()> {
        node.tick();
        node.submit(Asker(1), submission(1, agent(1)));
        let actions = node.take_actions()?;
        let chores = actions.into_iter().filter_map(|action| match action {
            Action::Do(chore) => Some(chore),
            _ => None,
        });
        for chore in node.take_batch()?.into_iter().chain(chores) {
            if chore.name() == "Checkpoint" {
                disk.cut_power_after(disk.operations());
            }
            node.did(chore.run());
        }
        Ok(())
    };
    let error = (0..100).find_map(|_| go_on().err()).unwrap();
    assert!(matches!(error, Error::Store(_)), "{error}");
    assert!(matches!(node.take_actions(), Err(Error::Stopped)));
    assert!(matches!(node.take_batch(), Err(Error::Stopped)));
    drop(node);
    let disk = disk.after_power_cut(1);
    Node::open_simulated(directory.path(), &disk, config()).unwrap();
}

#[test]
fn what_is_no_record_and_no_piece_harms_nobody() {
    let mut machines = Machines::new(3);
    machines.submit(1, begin());
    let actions = machines.node(1).take_actions().unwrap();
    let append = actions.into_iter().find_map(|action| match action {
        Action::Tell(NodeId(2), Message { word, .. }) => match word {
            Word::Raft(message) if !message.entries.is_empty() => Some(message),
            _ => None,
        },
        _ => None,
    });
    let mut append = append.unwrap();
    append.entries[0].data.pop();
    machines.hear(1, 2, Word::Raft(append));
    let record = RecordNumber(1_000);
    let bytes = vec![1, 2, 3];
    let place = 0;
    for from in [3, 1] {
        let bytes = bytes.clone();
        let piece = Word::Piece {
            record,
            place,
            bytes,
        };
        let piece = machines.message(from, piece);
        machines.node(2).receive(NodeId(from), piece);
        let actions = machines.node(2).take_actions().unwrap();
        let chores = actions
            .iter()
            .filter(|action| matches!(action, Action::Do(_)));
        assert_eq!(chores.count(), usize::from(from == 1), "from {from}");
        for action in actions {
            if let Action::Do(chore) = action {
                machines.node(2).did(chore.run());
            }
        }
    }
    for _ in 0..30 {
        machines.node(1).tick();
        machines.settle();
    }
    machines.node(2).read(Asker(0));
    machines.settle();
    assert_eq!(machines.answers.last(), Some(&(Asker(0), Answer::Current)));
}
