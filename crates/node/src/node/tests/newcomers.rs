//! Machines that begin with an empty directory, for the first time or since their disk died.

use super::*;
use crate::fitness::Fitness;
use crate::newcomer::{End, Place, Waiting};
use colossal_core::testing::Dice;
use raft::eraftpb::{self, MessageType};

impl Machines {
    /// The machine starts again on an empty disk.
    fn lose_disk(&mut self, id: u16) {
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

/// Before that, the machine that lost its disk could help someone lead who lacks the record.
#[test]
fn a_machine_that_forgot_a_record_helps_nobody_lead_without_it() {
    let mut machines = Machines::new(3);
    let late = machines.nodes.remove(&NodeId(3)).unwrap();
    machines.ask(1, agent(0));
    machines.lose_disk(2);
    let first = machines.nodes.remove(&NodeId(1)).unwrap();
    machines.nodes.insert(NodeId(3), late);
    machines.wait(100);
    assert_eq!(machines.node(3).leader(), None);
    let silent = Waiting::Silent(vec![NodeId(1)]);
    assert_eq!(machines.node(2).waits_for(), Some(silent));

    let last = first.0.applied();
    machines.nodes.insert(NodeId(1), first);
    machines.wait(100);
    for id in 1..=3 {
        assert!(machines.node(id).applied() >= last, "machine {id}");
        assert_eq!(machines.node(id).waits_for(), None);
    }
}

#[test]
fn a_machine_that_lacks_a_record_still_helps_nobody_lead_without_it() {
    let mut machines = Machines::new(3);
    let late = machines.nodes.remove(&NodeId(3)).unwrap();
    machines.ask(1, agent(0));
    machines.nodes.insert(NodeId(3), late);
    machines.lose_disk(2);
    machines.node(2).tick();
    // The others say how far they are, and then the leader dies before it sends anything.
    while let Some(told) = machines.go_on() {
        for (from, to, message) in told {
            if matches!(message.word, Word::HowFar) || place_in(&message).is_some() {
                machines.node(to.0).receive(from, message);
            }
        }
    }
    let first = machines.nodes.remove(&NodeId(1)).unwrap();
    assert_eq!(machines.node(2).waits_for(), Some(Waiting::Filling));
    machines.wait(100);
    assert_eq!(machines.node(3).leader(), None);
    assert_eq!(machines.node(2).leader(), None);

    let last = first.0.applied();
    machines.nodes.insert(NodeId(1), first);
    machines.wait(100);
    assert_eq!(machines.node(2).waits_for(), None);
    assert!(machines.node(3).applied() >= last);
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
        word: Word::HowFar,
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
    let asked = machines.message(2, Word::HowFar);

    machines.lose_disk(2);
    machines.node(2).tick();
    while machines.node(2).waits_for() != Some(Waiting::Filling) {
        for (from, to, message) in machines.go_on().unwrap() {
            machines.node(to.0).receive(from, message);
        }
        for late in [&asked, &confirms] {
            machines.node(1).receive(NodeId(2), late.clone());
        }
    }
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
    for seed in 0..300 {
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
    machines.lose_disk(2);
    machines.node(2).tick();
    // The leader says that there is more than it ever sends.
    while machines.last(2) == End::default() {
        machines.node(1).tick();
        for (from, to, mut message) in machines.go_on().unwrap() {
            if let Word::Place { place, .. } = &mut message.word {
                place.last.index += 1;
            }
            machines.node(to.0).receive(from, message);
        }
    }
    machines.settle();
    assert_eq!(machines.node(2).waits_for(), Some(Waiting::Filling));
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
