//! What became of a machine's `once` calls, on its way into the log.

use std::mem;

use colossal_core::testing::scripts::call;
use colossal_core::{Attempt, Evidence, Input, Sending, StepResult, Task, Time, tasks};

use super::{ANSWERED, DAY, Machines, NOW};
use crate::action::Action;
use crate::ids::NodeId;
use crate::message::Word;
use crate::node::REPEAT;

/// What one gateway had out when it died.
const CALLS: usize = 20;

fn books_much(_: &[Input]) -> StepResult {
    let book = |tag: usize| call(&tag.to_string(), Sending::Once, NOW);
    StepResult::Open((0..CALLS).map(book).collect())
}

/// Lets an agent make many calls that may go out only once, and one gateway have them.
fn begin_calls(machines: &mut Machines) -> Vec<Attempt> {
    machines.run_agent(books_much);
    let gateway = machines.node(1).name_gateway();
    for (_, action) in mem::take(&mut machines.wanted) {
        let Action::Claim(attempt) = action else {
            panic!("not a call to claim: {action:?}");
        };
        machines.node(1).claim(attempt, gateway);
    }
    machines.settle();
    let sent = mem::take(&mut machines.wanted).into_iter();
    let attempts = sent.map(|(_, action)| match action {
        Action::Call(errand) => errand.attempt,
        _ => panic!("not a call to send: {action:?}"),
    });
    attempts.collect()
}

#[test]
fn the_end_of_each_call_is_one_record() {
    let mut machines = Machines::new(1);
    let calls = begin_calls(&mut machines);
    assert_eq!(calls.len(), CALLS);
    let before = machines.node(1).applied();
    // The disk takes so long that none is in the log before all are known.
    for attempt in calls {
        machines.node(1).settled(attempt, Evidence::Lost);
        machines.node(1).take_actions().unwrap();
    }
    for _ in 0..3 * REPEAT {
        machines.node(1).tick();
        machines.node(1).take_actions().unwrap();
    }
    machines.settle();
    assert!(machines.node(1).claimed.unsaved().next().is_none());
    let records = machines.node(1).applied().0 - before.0;
    assert_eq!(records, u64::try_from(CALLS).unwrap());
}

#[test]
fn the_first_word_on_a_call_counts() {
    let mut machines = Machines::new(3);
    let attempt = machines.begin().attempt;
    machines.hand_over(2);
    let node = machines.node(1);
    node.settled(attempt, ANSWERED);
    node.settled(attempt, Evidence::Lost);
    let actions = node.take_actions().unwrap();
    let [Action::Tell(_, message)] = &actions[..] else {
        panic!("not one word to the leader: {actions:?}");
    };
    let evidence = ANSWERED;
    assert_eq!(message.word, Word::Evidence { attempt, evidence });
}

#[test]
fn another_leader_hears_of_the_end_of_each_call_until_the_log_has_it() {
    let mut machines = Machines::new(3);
    let calls = begin_calls(&mut machines);
    machines.hand_over(2);
    let node = machines.node(1);
    for attempt in calls {
        node.settled(attempt, Evidence::Lost);
    }
    let mut told = || {
        let actions = node.take_actions().unwrap().into_iter();
        let is_evidence = |action: &Action| {
            matches!(action, Action::Tell(NodeId(2), message)
                if matches!(message.word, Word::Evidence { .. }))
        };
        let count = actions.filter(is_evidence).count();
        for _ in 0..REPEAT {
            node.tick();
        }
        count
    };
    // The network loses all of it the first time.
    assert_eq!([told(), told()], [CALLS; 2]);
}

/// Whether the first machine's rows still have a call that is out or has to be stopped.
fn is_open(machines: &mut Machines) -> bool {
    tasks(machines.node(1).rows())
        .any(|task| matches!(task.unwrap(), Task::Send(_) | Task::Stop(_)))
}

#[test]
fn a_call_that_is_claimed_after_its_deadline_never_leaves_and_the_log_hears_so() {
    let mut machines = Machines::new(1);
    let attempt = machines.begin_claim();
    let gateway = machines.node(1).name_gateway();
    machines.node(1).claim(attempt, gateway);
    machines.node(1).set_time(Time(NOW.0 + 7 * DAY));
    machines.settle();
    assert!(machines.wanted.is_empty(), "{:?}", machines.wanted);
    assert!(!is_open(&mut machines));
    let claimed = &mut machines.node(1).claimed;
    assert_eq!(claimed.unsaved().next(), None);
    claimed.ended(gateway);
    assert!(claimed.is_gone(gateway));
}

#[test]
fn a_machine_that_begins_to_lead_tells_the_log_what_the_last_leader_never_heard() {
    let mut machines = Machines::new(3);
    let errand = machines.begin();
    machines.hand_over(2);
    let node = machines.node(1);
    node.settled(errand.attempt, ANSWERED);
    // The network loses the message that says so.
    node.take_actions().unwrap();
    machines.hand_over(1);
    assert!(!is_open(&mut machines));
}
