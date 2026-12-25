//! Requests from outside: each waits for as long as an agent has its message, and is settled once.

use std::collections::{BTreeMap, BTreeSet};

use crate::{Caller, Due, Event, Fate, Key, Part, Receipt, RequestId, Row, Stage, Task, limits};

use super::State;
use super::tree::is_deleted;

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
    assert_eq!(waiting, asked(state), "8: the requests that wait");
    for key in state.keys() {
        if let Key::Agent(agent, Part::Reply(turn)) = key {
            let drop = Due::DropReply(*agent, *turn);
            assert!(dues.contains_key(&drop), "8: a reply that stays");
        }
    }
}

/// What a settled request points to is there, unless it was deleted with a boundary.
fn check_proof(state: &State, receipt: &Receipt) {
    let (agent, proof) = match receipt.fate {
        Fate::Done | Fate::Waiting | Fate::PutAside => return,
        Fate::Answered(agent, turn) => (agent, Part::Reply(turn)),
        Fate::Failed(agent, turn) => (agent, Part::Failure(turn)),
    };
    let is_there = state.contains_key(&Key::Agent(agent, proof));
    assert!(
        is_there || is_deleted(state, agent),
        "8: {receipt:?} without a proof"
    );
}

/// The requests whose messages are in an inbox or an open turn.
fn asked(state: &State) -> BTreeSet<Id> {
    let mut asked = BTreeSet::new();
    for (key, row) in state {
        let Key::Agent(agent, part) = key else {
            continue;
        };
        let events: Vec<&Event> = match (part, row) {
            (Part::Inbox(_) | Part::Late(_) | Part::Event(..), Row::Queued(queued)) => {
                vec![&queued.event]
            }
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
