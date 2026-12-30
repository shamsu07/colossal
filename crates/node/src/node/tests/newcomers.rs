//! Machines that begin with an empty directory, for the first time or since their disk died.

mod leaders;

use super::*;
use crate::fitness::Fitness;
use crate::newcomer::{End, Place, Round, Waiting, is_new};
use colossal_core::testing::Dice;
use raft::eraftpb::{self, MessageType};

impl Machines {
    /// The machine starts again on an empty disk.
    pub(super) fn lose_disk(&mut self, id: u16) {
        self.disks.remove(&NodeId(id));
        self.start(id, TempDir::new().unwrap());
    }

    fn restart(&mut self, id: u16) {
        let (node, directory) = self.nodes.remove(&NodeId(id)).unwrap();
        drop(node);
        self.start(id, directory);
    }

    fn start(&mut self, id: u16, directory: TempDir) {
        let id = NodeId(id);
        let members = (1..=3).map(NodeId).collect();
        drop(self.nodes.remove(&id));
        let disk = self.disks.entry(id).or_default();
        let config = config(id, &members);
        let mut node = Node::open_simulated(directory.path(), disk, config).unwrap();
        node.set_time(NOW);
        self.nodes.insert(id, (node, directory));
    }

    /// Time passes for all of them.
    fn wait(&mut self, ticks: u64) {
        for _ in 0..ticks {
            for (node, _) in self.nodes.values_mut() {
                node.tick();
            }
            self.settle();
        }
    }

    /// The machine loses its disk and gets everything from the first one, but believes that there is
    /// one record more.
    fn fill_halfway(&mut self, id: u16) {
        self.lose_disk(id);
        self.node(id).tick();
        self.talk_until(
            |it| it.last(id) != End::default(),
            |it, (from, to, mut message)| {
                if let Word::Place { place, .. } = &mut message.word {
                    place.last.index += 1;
                }
                it.node(to.0).receive(from, message);
            },
        );
        self.settle();
        assert_eq!(self.node(id).waits_for(), Some(Waiting::Filling));
    }

    /// A machine with an empty disk hears how far the others are, and nothing else. Returns their
    /// answers.
    fn only_answer(&mut self, id: u16) -> Vec<(NodeId, Message)> {
        let mut answers = Vec::new();
        self.node(id).tick();
        for _ in [Round::First, Round::Second] {
            for (to, question) in self.said(id) {
                self.node(to.0).receive(NodeId(id), question);
                let said = self
                    .said(to.0)
                    .into_iter()
                    .map(|(_, message)| (to, message));
                answers.extend(said.filter(|(_, message)| place_in(message).is_some()));
            }
            for (from, answer) in &answers {
                self.node(id).receive(*from, answer.clone());
            }
        }
        self.said(id);
        assert_eq!(self.node(id).waits_for(), Some(Waiting::Filling));
        answers
    }

    /// Gives a machine what another one said to it. Returns what it says to that while its disk does
    /// nothing.
    fn hand_to(
        &mut self,
        to: u16,
        from: u16,
        said: Vec<(NodeId, Message)>,
    ) -> Vec<(NodeId, Message)> {
        for (_, message) in said.into_iter().filter(|(it, _)| *it == NodeId(to)) {
            self.node(to).receive(NodeId(from), message);
        }
        self.said(to)
    }

    /// The same if its disk does what it should.
    pub(super) fn hand_and_save(
        &mut self,
        to: u16,
        from: u16,
        said: Vec<(NodeId, Message)>,
    ) -> Vec<(NodeId, Message)> {
        let mut answers = self.hand_to(to, from, said);
        while let Some(batch) = self.node(to).take_batch().unwrap() {
            self.node(to).did(batch.run());
            answers.extend(self.said(to));
        }
        answers
    }

    /// Hands on what the machines say in this way, until it has come to this. The first one's time
    /// passes meanwhile.
    fn talk_until(
        &mut self,
        is_so: impl Fn(&mut Self) -> bool,
        hand_on: impl Fn(&mut Self, (NodeId, NodeId, Message)),
    ) {
        for _ in 0..MOST_ROUNDS {
            if is_so(self) {
                return;
            }
            self.node(1).tick();
            for told in self.go_on().unwrap_or_default() {
                hand_on(self, told);
            }
        }
        panic!("it never comes to that");
    }

    /// What a machine says, while its disk does nothing.
    pub(super) fn said(&mut self, id: u16) -> Vec<(NodeId, Message)> {
        let actions = self.node(id).take_actions().unwrap().into_iter();
        let said = actions.filter_map(|action| match action {
            Action::Tell(to, message) => Some((to, message)),
            _ => None,
        });
        said.collect()
    }

    fn last(&mut self, id: u16) -> End {
        self.node(id).log.last()
    }
}

/// What Raft of this machine says to the first one, which leads.
fn raft(machines: &mut Machines, kind: MessageType, from: u16) -> eraftpb::Message {
    let mut message = eraftpb::Message::default();
    message.set_msg_type(kind);
    (message.from, message.to) = (from.into(), 1);
    message.term = machines.node(1).log.replica.term();
    message
}

fn place_in(message: &Message) -> Option<Place> {
    match message.word {
        Word::Place { place, .. } => Some(place),
        _ => None,
    }
}

#[test]
fn a_lost_disk_is_filled_while_nobody_wants_anything() {
    let mut machines = Machines::new(3);
    for id in 0..5 {
        machines.ask(1, agent(id));
    }
    machines.lose_disk(2);
    assert_eq!(
        machines.node(2).waits_for(),
        Some(Waiting::Silent(vec![NodeId(1), NodeId(3)]))
    );
    machines.wait(20);
    assert_eq!(machines.node(2).waits_for(), None);
    assert_eq!(machines.node(1).leader(), Some(NodeId(1)));
    assert_eq!(machines.last(2), machines.last(1));

    // The leader shows it for a moment, and then no longer.
    let lost = |machines: &mut Machines| machines.node(1).fitness(NodeId(2));
    assert_eq!(lost(&mut machines), Some(Fitness::Filling));
    machines.wait(40);
    assert_eq!(lost(&mut machines), Some(Fitness::Fit));
}

/// Its messages go before its own disk is done, so another machine may have confirmed the record.
#[test]
fn a_leader_counts_what_its_own_disk_lacks() {
    let mut machines = Machines::new(3);
    let before = machines.last(1);
    machines.submit(1, agent(0));
    let node = machines.node(1);
    node.take_actions().unwrap();
    let batch = node.take_batch().unwrap();
    let life = Life(1);
    let ask = Message {
        life,
        word: Word::HowFar(Round::Second),
    };
    node.receive(NodeId(2), ask);
    let answers = node.take_actions().unwrap().into_iter();
    let mut places = answers.filter_map(|action| match action {
        Action::Tell(NodeId(2), message) => place_in(&message),
        _ => None,
    });
    let place = places.next().unwrap();
    assert!(place.last > before, "{place:?}");
    drop(batch);
}

/// A leader that took them for new would believe that the machine has what went with its disk, and
/// never send it again.
#[test]
fn late_words_from_before_a_disk_was_lost_count_for_nothing() {
    let mut machines = Machines::new(3);
    machines.ask(1, agent(0));
    let mut confirms = raft(&mut machines, MessageType::MsgAppendResponse, 2);
    confirms.index = machines.last(1).index;
    let confirms = machines.message(2, Word::Raft(Box::new(confirms)));
    let asked = machines.message(2, Word::HowFar(Round::Second));

    machines.lose_disk(2);
    machines.node(2).tick();
    let is_filling = |it: &mut Machines| it.node(2).waits_for() == Some(Waiting::Filling);
    machines.talk_until(is_filling, |it, (from, to, message)| {
        it.node(to.0).receive(from, message);
        for late in [&asked, &confirms] {
            it.node(1).receive(NodeId(2), late.clone());
        }
    });
    for late in [&asked, &confirms] {
        machines.node(1).receive(NodeId(2), late.clone());
    }
    machines.wait(20);
    assert_eq!(machines.node(2).waits_for(), None);
    assert_eq!(machines.last(2), machines.last(1));
}

#[test]
fn a_first_start_ends_in_every_order() {
    colossal_log::faults::skip_syncs();
    for seed in 0..100 {
        let mut dice = Dice(seed);
        let mut machines = Machines::default();
        for id in 1..=3 {
            machines.start(id, TempDir::new().unwrap());
        }
        let mut on_their_way = Vec::new();
        for _ in 0..dice.roll(60) {
            let id = u16::try_from(1 + dice.roll(3)).unwrap();
            match dice.roll(12) {
                0 => machines.restart(id),
                1..4 => machines.node(id).tick(),
                4..6 => on_their_way.extend(machines.go_on().into_iter().flatten()),
                _ if on_their_way.is_empty() => {}
                _ => {
                    let next = dice.roll(on_their_way.len().try_into().unwrap());
                    let next = on_their_way.swap_remove(next.try_into().unwrap());
                    let (from, to, message) = next;
                    machines.node(to.0).receive(from, message);
                }
            }
        }
        machines.wait(60);
        for id in 1..=3 {
            assert_eq!(machines.node(id).waits_for(), None, "{id}, seed {seed}");
            assert!(machines.node(id).leader().is_some(), "{id}, seed {seed}");
        }
    }
}

#[test]
fn two_lost_disks_wait_for_a_person() {
    let mut machines = Machines::new(3);
    machines.ask(1, agent(0));
    machines.lose_disk(2);
    machines.lose_disk(3);
    machines.wait(100);
    for (id, other) in [(2, 3), (3, 2)] {
        let lost = Waiting::Lost(vec![NodeId(other)]);
        assert_eq!(machines.node(id).waits_for(), Some(lost));
    }
    assert!(machines.last(2) == End::default(), "someone led");
}

/// The leader may count on what the machine confirmed since it began.
#[test]
fn a_machine_that_stops_halfway_keeps_what_it_has() {
    let mut machines = Machines::new(3);
    for id in 0..5 {
        machines.ask(1, agent(id));
    }
    machines.fill_halfway(2);
    let last = machines.last(2);
    assert_eq!(last, machines.last(1));

    let third = machines.nodes.remove(&NodeId(3)).unwrap();
    machines.restart(2);
    assert_eq!(machines.last(2), last);
    machines.wait(5);
    assert_eq!(machines.last(2), last);
    machines.nodes.insert(NodeId(3), third);
    machines.wait(20);
    assert_eq!(machines.node(2).waits_for(), None);
}

#[test]
fn a_machine_waits_for_one_that_is_filled_itself() {
    let mut machines = Machines::new(3);
    machines.ask(1, agent(0));
    machines.fill_halfway(2);
    machines.lose_disk(3);
    machines.wait(20);
    let behind = Waiting::Behind(vec![NodeId(2)]);
    assert_eq!(machines.node(3).waits_for(), Some(behind));

    machines.ask(1, agent(1));
    machines.wait(20);
    for id in 1..=3 {
        assert_eq!(machines.node(id).waits_for(), None, "{id}");
        assert_eq!(machines.last(id), machines.last(1), "{id}");
    }
}

/// What the others said gave it a term, and its vote in that. If only its memory had them, a power
/// cut would let it vote in that term again.
#[test]
fn a_machine_is_whole_only_once_its_disk_has_what_it_promised() {
    let mut machines = Machines::default();
    for id in 1..=3 {
        machines.start(id, TempDir::new().unwrap());
    }
    machines.wait(3);
    // Nobody has a record yet, and nobody hears that the third wants to lead.
    machines.node(3).log.replica.campaign().unwrap();
    machines.said(3);
    machines.lose_disk(2);
    let directory = machines.nodes[&NodeId(2)].1.path().to_owned();

    machines.only_answer(2);
    let node = machines.node(2);
    assert_eq!(node.log.replica.term(), 1);
    let batch = node.take_batch().unwrap().unwrap();
    assert!(is_new(&directory).unwrap());

    node.did(batch.run());
    machines.said(2);
    let node = machines.node(2);
    assert_eq!(node.waits_for(), None);
    assert!(!is_new(&directory).unwrap());
    machines.restart(2);
    assert_eq!(machines.node(2).log.replica.term(), 1);
}

/// It claims less than what the machine may have confirmed since.
#[test]
fn an_answer_to_an_earlier_life_counts_for_nothing() {
    let mut machines = Machines::new(3);
    machines.lose_disk(2);
    let late = machines.only_answer(2);
    machines.lose_disk(2);
    for (from, answer) in late {
        machines.node(2).receive(from, answer);
        machines.said(2);
    }
    let silent = Waiting::Silent(vec![NodeId(1), NodeId(3)]);
    assert_eq!(machines.node(2).waits_for(), Some(silent));
}
