//! Who leads while a machine lacks what it once promised to keep, and that nothing saved is lost then.

use super::*;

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
    // The leader dies before it sends anything.
    machines.only_answer(2);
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

/// Without it nobody could lead before the leader is back, and the last one to lose its disk would
/// wait for good.
#[test]
fn the_others_go_on_when_the_leader_dies_while_a_machine_is_filled() {
    for has_lost_disk in [false, true] {
        let mut machines = Machines::new(3);
        machines.ask(1, agent(0));
        machines.lose_disk(2);
        machines.only_answer(2);
        let first = machines.nodes.remove(&NodeId(1)).unwrap();
        machines.wait(100);
        assert_eq!(machines.node(2).leader(), Some(NodeId(3)));
        assert_eq!(machines.node(2).waits_for(), None);
        assert!(matches!(machines.ask(3, begin()), Answer::Done(_)));

        machines.nodes.insert(NodeId(1), first);
        if has_lost_disk {
            machines.lose_disk(1);
        }
        machines.wait(100);
        assert_eq!(machines.node(1).waits_for(), None);
        assert_eq!(machines.last(1), machines.last(3));
    }
}

#[test]
fn a_machine_that_asks_votes_for_nobody() {
    let mut machines = Machines::new(3);
    machines.lose_disk(2);
    for kind in [MessageType::MsgRequestPreVote, MessageType::MsgRequestVote] {
        let mut vote = raft(&mut machines, kind, 1);
        (vote.to, vote.term, vote.log_term, vote.index) = (2, 100, 100, 100);
        let vote = machines.message(1, Word::Raft(Box::new(vote)));
        let said = machines.hand_and_save(2, 1, vec![(NodeId(2), vote)]);
        let is_raft = |(_, message): &(NodeId, Message)| matches!(message.word, Word::Raft(_));
        assert!(!said.iter().any(is_raft), "{said:?}");
    }
}

/// The third lacks the record, so nobody else can lead. That the record is saved is what only a leader
/// could say.
#[test]
fn a_machine_that_has_all_leads_before_it_knows_what_is_saved() {
    let mut machines = Machines::new(3);
    machines.submit(1, begin());
    machines.said(1);
    machines.lose_disk(2);
    machines.only_answer(2);
    // The leader's own disk does nothing, so nothing is saved yet.
    let last = machines.last(1);
    let mut said = Vec::new();
    for _ in 0..100 {
        machines.node(1).tick();
        said.extend(machines.said(1));
        let answers = machines.hand_and_save(2, 1, said);
        said = machines.hand_to(1, 2, answers);
    }
    assert_eq!(machines.last(2), last);
    assert!(machines.node(2).log.replica.applied() < last.index);
    assert!(machines.last(3) < last);

    machines.nodes.remove(&NodeId(1));
    machines.wait(100);
    assert_eq!(machines.node(3).leader(), Some(NodeId(2)));
    assert!(machines.node(3).applied().0 >= last.index);
}

/// A leader counts a promise of the lost disk until it hears of the new one. What it commits with that
/// may be missing in what the others said before.
#[test]
fn what_is_committed_with_an_old_promise_while_a_machine_asks_is_kept() {
    let mut machines = Machines::new(3);
    // The leader's disk is stuck, and only the second has the record in time.
    machines.submit(1, begin());
    let record = machines.said(1);
    let last = machines.last(1);
    let promise = machines.hand_and_save(2, 1, record.clone());
    machines.hand_to(1, 2, promise);

    // The second loses its disk, and only the third hears its question.
    machines.lose_disk(2);
    machines.node(2).tick();
    let question = machines.said(2);
    let answer = machines.hand_to(3, 2, question);
    machines.hand_to(2, 3, answer);

    // The leader counts the old promise and the third.
    let promise = machines.hand_and_save(3, 1, record);
    machines.hand_to(1, 3, promise);
    machines.node(1).tick();
    let commit = machines.said(1);
    machines.hand_and_save(3, 1, commit);
    assert_eq!(machines.node(3).applied().0, last.index);

    // The leader crashes, and only the second hears it now.
    machines.restart(1);
    assert!(machines.last(1) < last);
    let third = machines.nodes.remove(&NodeId(3)).unwrap();
    machines.wait(100);
    let silent = Waiting::Silent(vec![NodeId(3)]);
    assert_eq!(machines.node(2).waits_for(), Some(silent));
    assert_eq!(machines.node(1).leader(), None);

    machines.nodes.insert(NodeId(3), third);
    machines.wait(100);
    for id in 1..=3 {
        assert_eq!(machines.node(id).waits_for(), None, "{id}");
        assert!(machines.node(id).applied().0 >= last.index, "{id}");
    }
}

#[test]
fn an_answer_to_the_first_question_never_counts_as_one_to_the_second() {
    let mut machines = Machines::new(3);
    machines.lose_disk(2);
    machines.node(2).tick();
    let first = machines.said(2);
    let answers = [1, 3].map(|id| machines.hand_to(id, 2, first.clone()));
    // Both arrive twice.
    for _ in 0..2 {
        for (from, answer) in [1, 3].into_iter().zip(&answers) {
            machines.hand_to(2, from, answer.clone());
        }
    }
    let silent = Waiting::Silent(vec![NodeId(1), NodeId(3)]);
    assert_eq!(machines.node(2).waits_for(), Some(silent));
    machines.wait(100);
    assert_eq!(machines.node(2).waits_for(), None);
}
