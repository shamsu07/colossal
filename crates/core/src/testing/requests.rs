//! Requests from outside: each waits for as long as an agent has its message, and is settled once.

use std::collections::{BTreeMap, BTreeSet};

use crate::{
    AgentRef, Caller, Due, Event, Fate, Key, Part, Receipt, RequestId, Row, Stage, Task, limits,
};

use super::State;

type Id = (Caller, RequestId);

pub(super) fn check_requests(state: &State) {
    let dues: BTreeMap<&Due, _> = state
        .keys()
        .filter_map(|key| match key {
            Key::Task(Task::Wake(time, due)) => Some((due, *time)),
            _ => None,
        })
        .collect();
    let mut waiting = BTreeSet::new();
    for (key, row) in state {
        let (Key::Request(caller, id), Row::Receipt(receipt)) = (key, row) else {
            continue;
        };
        check_proof(state, receipt);
        let forget = dues.get(&Due::Forget(*caller, *id));
        if receipt.fate == Fate::Waiting {
            waiting.insert((*caller, *id));
            assert_eq!(forget, None, "8: a request that waits is to be forgotten");
        } else {
            let first = id.made.after(limits::REQUEST);
            assert!(
                forget.is_some_and(|time| *time >= first),
                "8: a receipt that stays or goes too early"
            );
        }
    }
    assert_eq!(waiting, asked(state, &dues), "8: the requests that wait");
    for key in state.keys() {
        if let Key::Agent(agent, Part::Reply(turn)) = key {
            let drop = Due::DropReply(*agent, *turn);
            assert!(dues.contains_key(&drop), "8: a reply that stays");
        }
    }
}

/// What a settled request points to is there.
fn check_proof(state: &State, receipt: &Receipt) {
    let proof = match receipt.fate {
        Fate::Done | Fate::Waiting | Fate::PutAside => return,
        Fate::Answered(agent, turn) => Key::Agent(agent, Part::Reply(turn)),
        Fate::Failed(agent, turn) => Key::Agent(agent, Part::Failure(turn)),
    };
    assert!(state.contains_key(&proof), "8: {receipt:?} without a proof");
}

/// The requests whose messages are in an inbox or an open turn.
fn asked<T>(state: &State, dues: &BTreeMap<&Due, T>) -> BTreeSet<Id> {
    let mut asked = BTreeSet::new();
    for (key, row) in state {
        let Key::Agent(agent, part) = key else {
            continue;
        };
        let events: Vec<&Event> = match (part, row) {
            (Part::Inbox(number), Row::Queued(queued)) => {
                if is_given_up(state, dues, *agent, *number) {
                    continue;
                }
                vec![&queued.event]
            }
            (Part::Event(_), Row::Queued(queued)) => vec![&queued.event],
            (Part::Step(turn, _), Row::Step(step)) => {
                let is_open = matches!(
                    state.get(&Key::Agent(*agent, Part::Head)),
                    Some(Row::Agent(head))
                        if head.turn == *turn && matches!(head.stage, Stage::Open(_))
                );
                if !is_open {
                    continue;
                }
                step.events.iter().collect()
            }
            _ => continue,
        };
        for request in events.into_iter().filter_map(Event::request) {
            assert!(asked.insert(request), "8: {request:?} is there twice");
        }
    }
    asked
}

/// Whether the agent ended, and the caller was told so.
fn is_given_up<T>(state: &State, dues: &BTreeMap<&Due, T>, agent: AgentRef, number: u64) -> bool {
    let has_ended = matches!(
        state.get(&Key::Agent(agent, Part::Head)),
        Some(Row::Agent(head)) if head.stage == Stage::Ended
    );
    let is_left = dues
        .keys()
        .any(|due| matches!(due, Due::GiveUp(of, first) if *of == agent && *first <= number));
    has_ended && !is_left
}
