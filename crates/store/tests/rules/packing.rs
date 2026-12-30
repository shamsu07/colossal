//! Records as the log holds them: small, and never read as anything else than what was written.

use std::collections::BTreeMap;
use std::fmt::Write;

use colossal_core::testing::Dice;
use colossal_core::{
    AgentChange, Effect, Entry, Error, Event, Evidence, Key, Limits, Money, NewCall, Outcome, Part,
    Record, RecordNumber, Refusal, Row, Sending, StepResult,
};
use colossal_store::{OwnerCount, decode_record, encode_record, is_record};

use crate::by_hand::{attempt, one_agent};
use crate::reads::Watched;
use crate::scripts::call;
use crate::world::World;

type State = BTreeMap<Key, Row>;

/// Text that is as hard to squeeze as people's.
fn words(dice: &mut Dice, count: usize) -> String {
    const WORDS: &[&str] = &[
        "ask", "book", "day", "flight", "it", "low", "of", "rain", "the",
    ];
    let mut words = String::new();
    for _ in 0..count {
        words += dice.pick(WORDS);
        words += &dice.roll(1_000).to_string();
        words += " ";
    }
    words
}

fn ask(world: &World, tag: &str, text: &str) -> StepResult {
    let Effect::Call(call) = call(tag, Sending::Repeat, world.time) else {
        unreachable!("it is a call");
    };
    let content = text.as_bytes().to_vec();
    StepResult::Open(vec![Effect::Call(NewCall { content, ..call })])
}

fn bytes(rows: &State, record: &Record, world: &World) -> Vec<u8> {
    let mut bytes = Vec::new();
    encode_record(rows, (OwnerCount(1), world.time), record, &mut bytes).unwrap();
    bytes
}

/// An agent that asks a model, looks something up, and asks again with all of it, for so many rounds.
/// Returns the last step, which isn't saved yet, and how long the records of the others are.
fn talk(rounds: u32) -> (World, Record, Vec<usize>) {
    let mut dice = Dice(1);
    let mut world = one_agent(Limits::NONE);
    let tools = words(&mut dice, 200);
    let mut talk = String::new();
    let mut lengths = Vec::new();
    let mut save = |world: &mut World, result, answer: &str| {
        let record = Record::Step(world.step(1, result));
        lengths.push(bytes(&world.state, &record, world).len());
        let step = u32::try_from(lengths.len()).unwrap();
        world.apply(record).unwrap();
        let evidence = Evidence::Answered {
            answer: answer.into(),
            cost: Money(1),
        };
        world
            .settle(attempt(world, 1, 1, step, 0), evidence)
            .unwrap();
    };
    for _ in 0..rounds {
        let [said, found] = [(); 2].map(|()| words(&mut dice, 10));
        let request = format!("{{talk: [{talk}], tools: {tools}}}");
        let result = ask(&world, "model", &request);
        save(&mut world, result, &said);
        let result = ask(&world, "tool", &said[..20]);
        save(&mut world, result, &found);
        write!(talk, "{{said: {said}}}, {{found: {found}}},").unwrap();
    }
    let request = format!("{{talk: [{talk}], tools: {tools}}}");
    let last = Record::Step(world.step(1, ask(&world, "model", &request)));
    (world, last, lengths)
}

fn asked(record: &Record) -> &StepResult {
    match record {
        Record::Step(step) => &step.result,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_long_job_adds_only_what_is_new_to_the_log() {
    let (world, last, lengths) = talk(40);
    let plain = postcard::to_allocvec(&last).unwrap().len();
    assert!(plain > 8_000, "{plain}");
    let bytes = bytes(&world.state, &last, &world);
    assert!(bytes.len() < 400, "{}", bytes.len());
    // Only the first request is whole.
    assert!(
        lengths[1..].iter().all(|length| *length < 400),
        "{lengths:?}"
    );
}

/// They may have been given megabytes.
#[test]
fn packing_a_step_reads_those_before_it_once() {
    let (world, last, _) = talk(3);
    let watched = Watched::new(&world);
    let stamp = (OwnerCount(1), world.time);
    encode_record(&watched, stamp, &last, &mut Vec::new()).unwrap();
    assert_eq!(watched.steps_read(), 1);
}

#[test]
fn a_step_that_comes_too_late_is_refused_without_the_rows_that_it_was_packed_against() {
    type Harm = fn(&World) -> AgentChange;
    let harms: [Harm; 2] = [
        |world| AgentChange::EndTurn(world.by_id(1).turn),
        |_| AgentChange::End,
    ];
    for harm in harms {
        let (mut world, last, _) = talk(3);
        let bytes = bytes(&world.state, &last, &world);
        let agent = world.agent(1);
        world.change(agent, harm(&world)).unwrap();
        let requests = world.count(|part| matches!(part, Part::Request(_)));
        assert_eq!(requests, 0);
        let (_, late) = decode_record(&*world.state, &mut &*bytes).unwrap();
        assert!(matches!(
            try_on(&world.state, late),
            Err(Refusal::Stale | Refusal::NoAgent)
        ));
    }
}

/// What the core says to this record.
fn try_on(rows: &State, record: Record) -> Result<(), Refusal> {
    let entry = Entry {
        number: RecordNumber(1_000),
        time: colossal_core::Time(0),
        record,
    };
    match colossal_core::apply(&mut rows.clone(), entry) {
        Ok(_) => Ok(()),
        Err(Error::Refused(refusal)) => Err(refusal),
        Err(Error::Rows(error)) => panic!("{error}"),
    }
}

#[test]
fn a_machine_with_other_rows_than_the_leader_stops() {
    let (world, last, _) = talk(3);
    let bytes = bytes(&world.state, &last, &world);
    let rows: &State = &world.state;
    assert_eq!(decode_record(rows, &mut &*bytes).unwrap().1, last);
    let mut packed_against = Vec::new();
    for (key, row) in rows {
        let Some(other) = with_other_text(row) else {
            continue;
        };
        let mut changed = rows.clone();
        changed.insert(key.clone(), other);
        let mut missing = rows.clone();
        missing.remove(key);
        let is_read = [changed, missing].map(|rows| decode_record(&rows, &mut &*bytes).is_ok());
        assert_eq!(is_read[0], is_read[1], "{key:?}");
        if !is_read[0] {
            packed_against.push(match key {
                Key::Agent(_, Part::Request(effect)) => ("request of step", effect.step.0),
                Key::Agent(_, Part::Step(_, step)) => ("events of step", step.0),
                Key::Agent(_, Part::Event(..)) => ("next events", 7),
                other => panic!("{other:?}"),
            });
        }
    }
    let right = [
        ("request of step", 5),
        ("next events", 7),
        ("events of step", 6),
    ];
    assert_eq!(packed_against, right);
}

/// The row with another text in the place of a request's, or of the first event's.
fn with_other_text(row: &Row) -> Option<Row> {
    let mut row = row.clone();
    let event = match &mut row {
        Row::Request(request) => {
            request.content[0] ^= 1;
            return Some(row);
        }
        Row::Step(saved) => saved.events.first_mut(),
        Row::Queued(queued) => Some(&mut queued.event),
        _ => None,
    };
    let Some(Event::Resolved {
        outcome: Outcome::Answered(answer),
        ..
    }) = event
    else {
        return None;
    };
    answer[0] ^= 1;
    Some(row)
}

/// A peer can send a right checksum around anything.
#[test]
fn no_forged_byte_makes_another_request() {
    let (world, last, _) = talk(3);
    let bytes = bytes(&world.state, &last, &world);
    let (mut refused, mut stale) = (0, 0);
    for place in 8..bytes.len() {
        for flip in [1, 2, 0x10, 0x80, 0xff] {
            let mut forged = bytes.clone();
            forged[place] ^= flip;
            let checksum = crc32fast::hash(&forged[8..]);
            forged[4..8].copy_from_slice(&checksum.to_le_bytes());
            let Ok((_, record)) = decode_record(&*world.state, &mut &*forged) else {
                refused += 1;
                continue;
            };
            assert!(is_record(&forged));
            if asked(&record) != asked(&last) {
                stale += 1;
                assert!(try_on(&world.state, record).is_err(), "{place}");
            }
        }
    }
    assert!(refused > 500 && stale > 50, "{refused}, {stale}");
}
