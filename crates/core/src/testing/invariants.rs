//! What always holds, by the numbers of the list in the crate's documentation.

use std::collections::{BTreeMap, BTreeSet};
use std::slice;

use crate::{
    Agent, AgentRef, Budget, Call, Due, Event, Key, Money, Name, Origin, Outcome, Part, Period,
    Place, Row, Section, Sender, Share, Span, Stage, Task, Wait, WaitOn, When, limits,
};

use super::State;
use super::people::check_people;
use super::programs::check_programs;
use super::requests::check_requests;
use super::tools::check_tools;
use super::tree::{check_tree, levels};

/// Checks the rows against each other.
pub fn check(state: &State) {
    let mut sums: BTreeMap<Place, Sums> = BTreeMap::new();
    let mut tasks = BTreeSet::new();
    let dues: BTreeSet<&Due> = state.keys().filter_map(due).collect();
    for (agent, rows) in agents(state) {
        let head = head(&rows);
        check_turn(head, &rows);
        check_counts(head, &rows);
        check_saved(agent, head, &rows);
        check_lists(head, &rows);
        expect_tasks(agent, head, &rows, &mut tasks);
        for due in leftovers(agent, head, &rows) {
            assert!(dues.contains(&due), "7: nothing brings {due:?}");
        }
        let size = |(part, row): (&&Part, &&Row)| Key::Agent(agent, (*part).clone()).bytes(row);
        let bytes: u64 = rows.iter().map(size).sum();
        assert_eq!(head.bytes, bytes, "6: the bytes of {agent}");
        for level in levels(state, Place::Agent(agent)) {
            let is_inside = level != Place::Agent(agent);
            let sums = sums.entry(level).or_default();
            sums.bytes += bytes;
            sums.agents += u64::from(is_inside && head.stage != Stage::Ended);
            sums.calls.extend(calls(&rows).map(|(_, call)| *call));
        }
    }
    check_addresses(state);
    check_senders(state);
    check_requests(state);
    check_people(state);
    check_programs(state);
    check_tools(state);
    check_tree(state);
    check_budgets(state, sums);
    let found = state.keys().filter_map(|key| match key {
        // These may outlast what they are for, and find nothing then.
        Key::Task(Task::Wake(
            _,
            Due::End(_)
            | Due::Discard(..)
            | Due::Deliver(..)
            | Due::Trim(..)
            | Due::GiveUp(_)
            | Due::Clear(..)
            | Due::DropVersion(..)
            | Due::Erase(_)
            // `requests` checks these.
            | Due::Forget(..)
            | Due::DropReply(..),
        )) => None,
        Key::Task(task) => Some(task.clone()),
        _ => None,
    });
    assert_eq!(found.collect::<BTreeSet<_>>(), tasks, "7: the tasks");
}

/// An agent hears the name of those that it made, and of nobody else.
fn check_senders(state: &State) {
    for (key, row) in state {
        let Key::Agent(receiver, _) = key else {
            continue;
        };
        let events = match row {
            Row::Queued(queued) => slice::from_ref(&queued.event),
            Row::Step(step) => &step.events,
            Row::Failure(failure) => &failure.events,
            _ => continue,
        };
        for event in events {
            let (Event::Message(message)
            | Event::Resolved {
                outcome: Outcome::Received(message),
                ..
            }) = event
            else {
                continue;
            };
            let Sender::Agent(sender) = message.from.sender() else {
                continue;
            };
            // It may be gone by now.
            if let Some(Row::Agent(head)) = state.get(&Key::Agent(sender, Part::Head)) {
                let is_helper = head.maker == Some(*receiver);
                let from = if is_helper {
                    Origin::Helper(sender, head.name.clone())
                } else {
                    Origin::Agent(sender)
                };
                assert_eq!(message.from, from, "12: what {receiver} hears");
            }
        }
    }
}

fn check_addresses(state: &State) {
    let living = state.iter().filter_map(|(key, row)| match (key, row) {
        (Key::Agent(agent, Part::Head), Row::Agent(head)) if head.stage != Stage::Ended => {
            Some((agent.id, agent.birth))
        }
        _ => None,
    });
    let addresses = state.iter().filter_map(|(key, row)| match (key, row) {
        (Key::Address(id), Row::Birth(birth)) => Some((*id, *birth)),
        _ => None,
    });
    assert!(
        living.eq(addresses),
        "1: addresses and living agents differ"
    );
}

fn due(key: &Key) -> Option<&Due> {
    match key {
        Key::Task(Task::Wake(_, due)) => Some(due),
        _ => None,
    }
}

/// What has to go or to move on at some time.
fn leftovers(agent: AgentRef, head: &Agent, rows: &AgentRows<'_>) -> BTreeSet<Due> {
    let mut leftovers = BTreeSet::new();
    if head.stage == Stage::Ended {
        leftovers.insert(Due::Erase(agent));
        return leftovers;
    }
    for part in rows.keys() {
        match part {
            Part::Failure(turn) => leftovers.insert(Due::Discard(agent, *turn)),
            Part::Outgoing(to, _) => leftovers.insert(Due::Deliver(agent, *to)),
            Part::Item(list, number) => {
                let saved = rows.get(&Part::List(list.clone()));
                let is_cut = matches!(saved, Some(Row::Span(span)) if *number < span.start);
                is_cut && leftovers.insert(Due::Trim(agent, list.clone()))
            }
            _ => false,
        };
    }
    leftovers
}

#[derive(Default)]
struct Sums {
    agents: u64,
    bytes: u64,
    calls: Vec<Call>,
}

type AgentRows<'a> = BTreeMap<&'a Part, &'a Row>;

fn agents(state: &State) -> BTreeMap<AgentRef, AgentRows<'_>> {
    let mut agents: BTreeMap<_, AgentRows> = BTreeMap::new();
    for (key, row) in state {
        if let Key::Agent(agent, part) = key {
            agents.entry(*agent).or_default().insert(part, row);
        }
    }
    agents
}

fn head<'a>(rows: &AgentRows<'a>) -> &'a Agent {
    match rows.get(&Part::Head) {
        Some(Row::Agent(head)) => head,
        other => panic!("rows without a head: {other:?}"),
    }
}

fn calls<'a>(rows: &AgentRows<'a>) -> impl Iterator<Item = (&'a Part, &'a Call)> {
    rows.iter().filter_map(|(part, row)| match row {
        Row::Call(call) => Some((*part, call)),
        _ => None,
    })
}

fn waits<'a>(rows: &AgentRows<'a>) -> impl Iterator<Item = (&'a Part, &'a Wait)> {
    rows.iter().filter_map(|(part, row)| match row {
        Row::Wait(wait) => Some((*part, wait)),
        _ => None,
    })
}

fn count(rows: &AgentRows<'_>, belongs: impl Fn(&Part) -> bool) -> u32 {
    let count = rows.keys().filter(|part| belongs(part)).count();
    u32::try_from(count).unwrap()
}

fn check_turn(head: &Agent, rows: &AgentRows<'_>) {
    let events = count(rows, |part| is_for_open(head, part));
    let drafts = count(rows, |part| {
        matches!(part, Part::ValueDraft(..) | Part::ListDraft(..))
    });
    match head.stage {
        Stage::Open(turn) => {
            assert_eq!(turn.events, events, "1: the events of the open turn");
            let waits =
                waits(rows).any(|(part, _)| matches!(part, Part::Wait(id) if id.turn == head.turn));
            assert!(events > 0 || waits, "1: an open turn that never wakes");
        }
        Stage::Idle => {
            assert_eq!(events, 0, "2: events of no turn");
            assert_eq!(drafts, 0, "3: writes of no turn");
        }
        Stage::Ended => {
            assert_eq!(head.waits, 0, "2: an ended agent waits");
            assert_eq!(head.held, None, "an ended agent is held");
        }
    }
    for part in rows.keys() {
        if let Part::Step(turn, _) = part {
            let is_open = matches!(head.stage, Stage::Open(_)) && *turn == head.turn;
            let is_aside = rows.contains_key(&Part::Failure(*turn));
            let is_ended = head.stage == Stage::Ended;
            assert!(is_open || is_aside || is_ended, "3: steps of a done turn");
        }
    }
}

/// Whether it is an event for the open turn.
fn is_for_open(head: &Agent, part: &Part) -> bool {
    let is_open = matches!(head.stage, Stage::Open(_));
    is_open && matches!(part, Part::Event(turn, _) if *turn == head.turn)
}

/// The open turn knows without looking what its steps hold and whose messages they took in.
fn check_saved(agent: AgentRef, head: &Agent, rows: &AgentRows<'_>) {
    let taken = rows.keys().filter_map(|part| match part {
        Part::Taken(caller, id) => Some((*caller, *id)),
        _ => None,
    });
    let taken: BTreeSet<_> = taken.collect();
    let Stage::Open(turn) = head.stage else {
        assert!(taken.is_empty(), "8: requests of a turn that is over");
        return;
    };
    let mut asked = BTreeSet::new();
    let mut bytes = 0;
    for (part, row) in rows {
        if let (Part::Step(of, _), Row::Step(step)) = (part, row)
            && *of == head.turn
        {
            asked.extend(step.events.iter().filter_map(Event::request));
            bytes += Key::Agent(agent, (*part).clone()).bytes(row);
        }
    }
    assert_eq!(taken, asked, "8: whose messages the open turn took in");
    assert_eq!(usize::try_from(turn.requests).unwrap(), taken.len());
    assert_eq!(turn.saved, bytes, "3: the bytes of the saved steps");
    assert!(turn.saved <= limits::STEPS_IN_TURN && turn.written <= limits::WRITES_IN_TURN);
}

fn check_counts(head: &Agent, rows: &AgentRows<'_>) {
    let events = count(rows, |part| {
        matches!(part, Part::Inbox(_) | Part::Late(_) | Part::Event(..)) && !is_for_open(head, part)
    });
    assert_eq!(head.inbox.events, events, "2: the events of the inbox");
    if head.inbox.events > 0 {
        let shares = rows.values().filter_map(|row| match row {
            Row::Share(share) => Some(*share),
            _ => None,
        });
        let sum = shares.fold(Share::default(), |sum, share| Share {
            messages: sum.messages + share.messages,
            bytes: sum.bytes + share.bytes,
        });
        assert_eq!(head.inbox.messages, sum.messages, "2: the shares");
        assert_eq!(head.inbox.message_bytes, sum.bytes, "2: the shares' bytes");
    }
    if head.stage != Stage::Ended {
        let inside = count(rows, |part| {
            matches!(part, Part::Helper(_) | Part::Boundary(_))
        });
        assert_eq!(head.inside, inside, "11: what is inside");
    }
    let open: Vec<_> = waits(rows).collect();
    assert_eq!(usize::try_from(head.waits).unwrap(), open.len(), "2: waits");
    let owed: u64 = open.iter().map(|(_, wait)| wait.room).sum();
    assert_eq!(head.owed, owed, "6: the room set aside");
    let calls: Vec<_> = calls(rows).collect();
    assert_eq!(usize::try_from(head.calls).unwrap(), calls.len(), "calls");
    let questions = count(rows, |part| matches!(part, Part::Question(_)));
    let asked = open.iter().filter(|(_, wait)| wait.on == WaitOn::Person);
    assert_eq!(
        usize::try_from(questions).unwrap(),
        asked.count(),
        "questions"
    );
    check_sent(head, rows);
}

/// Each call has its request, and the open turn keeps its longest.
fn check_sent(head: &Agent, rows: &AgentRows<'_>) {
    let mut wanted: BTreeSet<_> = calls(rows)
        .filter_map(|(part, _)| match part {
            Part::Call(effect) => Some(*effect),
            _ => None,
        })
        .collect();
    let mut found = BTreeMap::new();
    for (part, row) in rows {
        if let (Part::Request(effect), Row::Request(request)) = (part, row) {
            found.insert(*effect, crate::event::length(&request.content));
        }
    }
    if let Stage::Open(turn) = head.stage {
        let of_turn = found.iter().filter(|(effect, _)| effect.turn == head.turn);
        let longest = of_turn.max_by_key(|(effect, bytes)| (**bytes, **effect));
        let longest = longest.map(|(call, bytes)| (*call, *bytes));
        let noted = turn.longest.map(|it| (it.call, it.bytes));
        assert_eq!(noted, longest, "the longest request of the turn");
        wanted.extend(turn.longest.map(|it| it.call));
    }
    assert!(found.keys().eq(&wanted), "the requests of the calls");
}

fn check_lists(head: &Agent, rows: &AgentRows<'_>) {
    if head.stage == Stage::Ended {
        return;
    }
    let mut items: BTreeMap<&Name, BTreeSet<u64>> = BTreeMap::new();
    for part in rows.keys() {
        if let Part::Item(list, number) = part {
            items.entry(list).or_default().insert(*number);
        }
    }
    for (list, items) in items {
        let saved = match rows.get(&Part::List(list.clone())) {
            Some(Row::Span(span)) => *span,
            _ => Span::default(),
        };
        let is_open = matches!(head.stage, Stage::Open(_));
        assert!(
            is_open || items.iter().all(|item| *item < saved.end),
            "3: items of no turn in {list:?}"
        );
        assert!(
            (saved.start..saved.end).all(|item| items.contains(&item)),
            "3: {list:?} lacks items"
        );
    }
}

fn expect_tasks(agent: AgentRef, head: &Agent, rows: &AgentRows<'_>, tasks: &mut BTreeSet<Task>) {
    assert_eq!(head.next.is_some(), head.has_work(), "a time for a step");
    tasks.extend(head.next.map(|next| match next {
        When::Now => Task::Step(agent),
        When::Later { time, .. } => Task::Wake(time, Due::Step(agent)),
    }));
    for (part, wait) in waits(rows) {
        let Part::Wait(effect) = part else { continue };
        tasks.insert(Task::Wake(wait.deadline, Due::Deadline(agent, *effect)));
        let has_question = rows.contains_key(&Part::Question(*effect));
        assert_eq!(
            wait.on == WaitOn::Person,
            has_question,
            "a question for its wait"
        );
        let has_call = rows.contains_key(&Part::Call(*effect));
        assert_eq!(wait.on == WaitOn::Call, has_call, "a call for its wait");
    }
    for (part, call) in calls(rows) {
        let Part::Call(effect) = part else { continue };
        let effect = *effect;
        tasks.extend(call.task(crate::CallName { agent, effect }));
        let is_wanted = rows.contains_key(&Part::Wait(effect));
        assert_eq!(call.wanted, is_wanted, "2: a call without its wait");
        assert!(
            call.terms.sending != crate::Sending::Once || call.attempt <= 1,
            "5: a `once` call with a second attempt"
        );
    }
}

fn check_budgets(state: &State, mut sums: BTreeMap<Place, Sums>) {
    for (key, row) in state {
        if let Some(owner @ Place::Boundary(_)) = key.owner() {
            for level in levels(state, owner) {
                sums.entry(level).or_default().bytes += key.bytes(row);
            }
        }
    }
    for (key, row) in state {
        let (place, budget) = match (key, row) {
            (Key::Boundary(id, Section::Head), Row::Boundary(head)) => {
                (Place::Boundary(*id), &head.budget)
            }
            (Key::Agent(agent, Part::Head), Row::Agent(head)) => {
                (Place::Agent(*agent), &head.budget)
            }
            _ => continue,
        };
        check_budget(place, budget, &sums.remove(&place).unwrap_or_default());
    }
}

fn check_budget(place: Place, budget: &Budget, sums: &Sums) {
    let limits = budget.limits;
    assert_eq!(budget.agents, sums.agents, "the agents in {place}");
    assert!(budget.agents <= limits.agents, "the agents in {place}");
    assert_eq!(budget.bytes, sums.bytes, "6: the bytes of {place}");
    assert!(budget.bytes <= limits.bytes, "6: over {place}'s bytes");
    for (period, tally) in Period::ALL.into_iter().zip(budget.spending) {
        let held = sums.calls.iter().filter_map(Call::held);
        let held = held.filter(|(_, since)| period.number(*since) == tally.number);
        let held = held.fold(Money::ZERO, |sum, (worst, _)| sum.plus(worst));
        assert_eq!(tally.held, held, "4: set aside in {place} for {period:?}");
        assert!(
            tally.spent.plus(tally.held) <= limits.money(period),
            "4: over {place}'s limit for {period:?}"
        );
    }
}
