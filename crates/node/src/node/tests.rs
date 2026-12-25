use std::collections::BTreeMap;

use colossal_core::testing::scripts::{HOME, TOP, booker};
use colossal_core::{
    AgentId, Attempt, Caller, CodeVersion, Digest, Key, Limits, Micros, Money, NewAgent, Record,
    RecordNumber, Refusal, Request, RequestId, Row, Task, tasks,
};
use colossal_store::faults::SimulatedDisk;
use raft::eraftpb::{self, ConfState, MessageType, SnapshotMetadata};
use tempfile::TempDir;

use super::*;
use crate::action::Errand;

const NOW: Time = Time(1_798_329_540_000);
const DAY: u64 = 24 * 60 * 60 * 1_000;

const ANSWERED: Evidence = Evidence::Answered {
    answer: Vec::new(),
    cost: Money(1),
};

/// Machines on a perfect network, with whatever they want from their caller.
struct Machines {
    nodes: BTreeMap<NodeId, (Node, TempDir)>,
    answers: Vec<(Asker, Answer)>,
    /// What isn't done for them.
    wanted: Vec<(NodeId, Action)>,
    askers: u64,
}

impl Machines {
    /// The first of so many leads.
    fn new(count: u16) -> Self {
        colossal_log::faults::skip_syncs();
        let members: BTreeSet<_> = (1..=count).map(NodeId).collect();
        let open = |&id: &NodeId| {
            let directory = TempDir::new().unwrap();
            let config = config(id, &members);
            let mut node = Node::open(directory.path(), config).unwrap();
            node.set_time(NOW);
            (id, (node, directory))
        };
        let mut machines = Self {
            nodes: members.iter().map(open).collect(),
            answers: Vec::new(),
            wanted: Vec::new(),
            askers: 0,
        };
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
        while let Some(told) = self.go_on() {
            for (from, to, message) in told {
                if let Some((node, _)) = self.nodes.get_mut(&to) {
                    node.receive(from, message);
                }
            }
        }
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
                    Action::Do(chore) => chores.push(chore),
                    Action::Forget(_) | Action::Claim(_) | Action::Call(_) | Action::Stop(_) => {
                        self.wanted.push((id, action))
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

    fn submit(&mut self, to: u16, record: Record) -> Asker {
        self.askers += 1;
        let asker = Asker(self.askers);
        let submission = Submission::try_from(record).unwrap();
        self.node(to).submit(asker, submission);
        asker
    }

    /// Asks this machine for a record, and waits for the answer.
    fn ask(&mut self, to: u16, record: Record) -> Answer {
        let asker = self.submit(to, record);
        self.settle();
        let (heard, answer) = self.answers.pop().unwrap();
        assert_eq!((heard, self.answers.len()), (asker, 0));
        answer
    }

    /// Makes the boundaries and an agent that books something, up to the call for that.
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
        for (id, parent) in [(TOP, None), (HOME, Some(TOP))] {
            let limits = Limits::NONE;
            let record = Record::MakeBoundary { id, parent, limits };
            assert!(matches!(self.ask(1, record), Answer::Done(_)));
        }
        assert!(matches!(self.ask(1, agent(1)), Answer::Done(_)));
        let job = self.node(1).take_job().unwrap().unwrap();
        let ran = Ran::Step {
            events: 1,
            ran: Micros(1),
            digest: Digest([0; 32]),
            result: booker(&[job.run.next]),
        };
        self.node(1).ran(job.id, ran);
        self.settle();
        let Some((NodeId(1), Action::Claim(attempt))) = self.wanted.pop() else {
            panic!("no call to claim");
        };
        attempt
    }

    /// Gives the lead to this machine.
    fn hand_over(&mut self, to: u16) {
        self.node(1).hand_over(NodeId(to));
        for _ in 0..3 {
            for id in 1..=3 {
                self.node(id).tick();
            }
            self.settle();
        }
        assert_eq!(self.node(1).leader(), Some(NodeId(to)));
    }

    fn hear(&mut self, from: u16, to: u16, word: Word) {
        self.node(to).receive(NodeId(from), Message(word));
        self.settle();
    }

    /// Whether the only call is still open, as this machine knows.
    fn has_call(&mut self, id: u16) -> bool {
        tasks(self.node(id).rows()).any(|task| matches!(task.unwrap(), Task::Send(_)))
    }
}

/// Takes a checkpoint whenever it can.
fn config(id: NodeId, members: &BTreeSet<NodeId>) -> Config {
    Config {
        id,
        members: members.clone(),
        memory: Memory {
            changes: 10 << 20,
            cache: 1 << 20,
        },
        log: 0,
        history: None,
        seed: [7; 32],
    }
}

fn request(nonce: u64) -> Request {
    Request {
        caller: Caller(1),
        id: RequestId { made: NOW, nonce },
        digest: Digest([0; 32]),
    }
}

fn agent(id: u64) -> Record {
    let new = NewAgent {
        id: AgentId(id.into()),
        boundary: HOME,
        code: CodeVersion(1),
        text: b"book it".to_vec(),
    };
    let request = request(id);
    Record::MakeAgent { request, new }
}

#[test]
fn a_machine_alone_is_its_own_majority() {
    let mut machines = Machines::new(1);
    let limits = Limits::NONE;
    let (id, parent) = (TOP, None);
    let record = Record::MakeBoundary { id, parent, limits };
    assert!(matches!(machines.ask(1, record), Answer::Done(_)));
    machines.node(1).read(Asker(0));
    machines.settle();
    assert_eq!(machines.answers, [(Asker(0), Answer::Current)]);
}

#[test]
fn any_machine_takes_questions_and_the_leaders_answer_comes_back() {
    let mut machines = Machines::new(3);
    let (id, parent, limits) = (TOP, None, Limits::NONE);
    let record = Record::MakeBoundary { id, parent, limits };
    let Answer::Done(number) = machines.ask(2, record.clone()) else {
        panic!("it was refused");
    };
    let refusal = Answer::Refused(Refusal::BoundaryExists);
    assert_eq!(machines.ask(3, record), refusal);
    machines.node(2).read(Asker(0));
    machines.settle();
    assert_eq!(machines.answers.pop(), Some((Asker(0), Answer::Current)));
    let rows = machines.node(2).rows();
    assert!(matches!(
        rows.get(&Key::Boundary(TOP)).unwrap(),
        Some(Row::Boundary(_))
    ));
    assert!(number > RecordNumber(0));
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
    assert_eq!(machines.node(1).claimed.evidence().count(), 0);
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
    let node = machines.node(1);
    node.settled(errand.attempt, ANSWERED);
    // The network loses the message that says so.
    node.take_actions().unwrap();
    node.gateway_ended(gateway);
    node.receive(NodeId(2), Message(Word::IsGone(gateway)));
    let actions = node.take_actions().unwrap();
    assert!(actions.is_empty(), "{actions:?}");
}

#[test]
fn a_call_that_is_claimed_after_its_deadline_stays_here() {
    let mut machines = Machines::new(1);
    let attempt = machines.begin_claim();
    let gateway = machines.node(1).name_gateway();
    machines.node(1).claim(attempt, gateway);
    machines.node(1).set_time(Time(NOW.0 + 7 * DAY));
    machines.settle();
    assert!(machines.wanted.is_empty(), "{:?}", machines.wanted);
    assert!(!machines.has_call(1));
}

#[test]
fn an_answer_from_anyone_but_the_leader_is_ignored() {
    let mut machines = Machines::new(3);
    machines.submit(2, agent(1));
    let actions = machines.node(2).take_actions().unwrap();
    let [Action::Tell(NodeId(1), Message(Word::Submit { number, .. }))] = &actions[..] else {
        panic!("not a question to the leader: {actions:?}");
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
    let large = |nonce| Record::Message {
        request: request(nonce),
        to: agent.id,
        text: vec![0; 1 << 20],
    };
    for nonce in 100..132 {
        machines.submit(1, large(nonce));
    }
    let late = machines.submit(1, large(200));
    let end = machines.submit(1, Record::End { agent });
    let actions = machines.node(1).take_actions().unwrap();
    let is_busy = |action: &Action| matches!(action, Action::Answer(_, Answer::Busy));
    assert_eq!(actions.iter().filter(|it| is_busy(it)).count(), 1);
    let told = actions.into_iter().find(is_busy);
    assert!(matches!(told, Some(Action::Answer(asker, _)) if asker == late));
    machines.settle();
    let ended = machines.answers.iter().find(|(asker, _)| *asker == end);
    assert!(matches!(ended, Some((_, Answer::Done(_)))));
    machines.answers.clear();
    assert_ne!(machines.ask(1, large(201)), Answer::Busy);
}

#[test]
fn a_snapshot_whose_state_is_not_here_is_not_taken() {
    let mut machines = Machines::new(3);
    let conf_state = Some(ConfState::from((vec![1, 2, 3], Vec::new())));
    let mut message = eraftpb::Message::default();
    message.set_msg_type(MessageType::MsgSnapshot);
    (message.from, message.to) = (1, 2);
    message.term = machines.node(1).log.replica.term();
    message.mut_snapshot().metadata = Some(SnapshotMetadata {
        conf_state,
        index: 1_000,
        term: message.term,
    });
    machines.hear(1, 2, Word::Raft(Box::new(message)));
    assert!(matches!(machines.ask(2, agent(1)), Answer::Refused(_)));
}

#[test]
fn no_piece_takes_the_place_of_a_copy_that_the_log_will_start_after() {
    let mut machines = Machines::new(3);
    let away = machines.nodes.remove(&NodeId(2)).unwrap();
    for id in 1..100 {
        machines.ask(1, agent(id));
    }
    machines.nodes.insert(NodeId(2), away);
    let is_snapshot = |message: &Message| matches!(&message.0, Word::Raft(it) if it.msg_type() == MessageType::MsgSnapshot);
    let snapshot = (0..1_000).find_map(|_| {
        machines.node(1).tick();
        let mut found = None;
        for (from, to, message) in machines.go_on()? {
            if is_snapshot(&message) {
                found = Some(message);
            } else {
                machines.node(to.0).receive(from, message);
            }
        }
        found
    });
    let piece = Word::Piece {
        record: RecordNumber(1_000),
        place: 0,
        bytes: vec![1],
    };
    let node = machines.node(2);
    node.receive(NodeId(1), snapshot.unwrap());
    node.receive(NodeId(1), Message(piece));
    machines.settle();
    let applied = machines.node(1).applied();
    assert_eq!(machines.node(2).applied(), applied);
}

#[test]
fn a_node_whose_disk_fails_has_to_be_opened_again() {
    let (directory, disk) = (TempDir::new().unwrap(), SimulatedDisk::default());
    let config = || config(NodeId(1), &[NodeId(1)].into());
    let mut node = Node::open_simulated(directory.path(), &disk, config()).unwrap();
    let mut go_on = || -> Result<()> {
        node.tick();
        node.submit(Asker(1), Submission::try_from(agent(1)).unwrap());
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
    let limits = Limits::NONE;
    let (id, parent) = (TOP, None);
    machines.submit(1, Record::MakeBoundary { id, parent, limits });
    let actions = machines.node(1).take_actions().unwrap();
    let append = actions.into_iter().find_map(|action| match action {
        Action::Tell(NodeId(2), Message(Word::Raft(message))) if !message.entries.is_empty() => {
            Some(message)
        }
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
        machines.node(2).receive(NodeId(from), Message(piece));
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
