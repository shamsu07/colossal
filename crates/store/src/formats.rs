//! Notices when stored bytes would be read as something else than what was written. `formats.txt`
//! has an example of every kind of key, row and record, and of every variant within them.
//!
//! A line of that file says for good what its bytes mean. If one no longer holds, the type it is
//! about needs a new version of its format, and lines of its own for that.

use std::collections::BTreeSet;
use std::fmt::{Debug, Write};
use std::num::NonZeroU64;

use colossal_core::testing::State;
use colossal_core::{
    Agent, AgentChange, BadAddress, Body, BoundaryChange, Breach, CallState, CodeVersion, Command,
    Deed, Door, Due, Effect, EffectId, Event, Evidence, Fate, Held, Key, Life, Limits, Lock,
    Longest, Member, Micros, Money, NoCall, OpenTurn, Origin, Outcome, OwnDoor, Part, Period,
    Place, Price, Queued, Reason, Record, Row, SavedStep, Section, Sender, Sending, Stage, Step,
    StepNumber, StepResult, StuckCause, Task, Term, Time, ToolRequest, WaitOn, Within,
};
use serde::{Serialize, de::DeserializeOwned};

use crate::envelope::{self, decode_row, encode_row};
use crate::key::Ordered;
use crate::partition::OwnerCount;
use crate::record::{Packed, decode_record, encode_record};

/// Each line has a type, bytes in hex, and what they mean.
const LINES: &str = include_str!("formats.txt");

/// Bytes in which many types can be read: small ones for variants and lengths, and larger ones so
/// that fields differ. Every second one has an address near its start, which no noise ever is.
fn noise(seed: u64) -> Vec<u8> {
    const ADDRESS: &[u8] = b"\x09https://a";
    let mut state = seed;
    let mut next = || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        u8::try_from(state >> 57).unwrap()
    };
    let bytes = (0..500).map(|_| if next() < 90 { next() % 4 } else { next() });
    let mut bytes: Vec<u8> = bytes.collect();
    if seed % 2 == 1 {
        let place = usize::try_from(seed / 2 % 8).unwrap();
        bytes.splice(place..place, ADDRESS.iter().copied());
    }
    bytes
}

/// Many values that begin like this, each with how many different bytes it is made of.
fn values<T>(
    start: u8,
    take: impl Fn(&mut &[u8]) -> Option<T>,
) -> impl Iterator<Item = (usize, T)> {
    (0..5_000).filter_map(move |seed| {
        let bytes = [&[start], &*noise(seed)].concat();
        let mut rest = &bytes[..];
        let value = take(&mut rest)?;
        let used = &bytes[..bytes.len() - rest.len()];
        let different = used.iter().collect::<BTreeSet<_>>().len();
        (used.len() < 110).then_some((different, value))
    })
}

fn variant(meaning: &str) -> &str {
    let end = meaning.find(|letter: char| !letter.is_alphanumeric());
    &meaning[..end.unwrap_or(meaning.len())]
}

fn from_hex(hex: &str) -> Vec<u8> {
    let places = (0..hex.len()).step_by(2);
    let bytes = places.map(|place| u8::from_str_radix(&hex[place..place + 2], 16).unwrap());
    bytes.collect()
}

/// Checks the lines of one type, and returns those that are missing.
fn check<T: Debug>(
    kind: &str,
    take: impl Fn(&mut &[u8]) -> Option<T> + Copy,
    write: impl Fn(&T) -> Vec<u8>,
    read: impl Fn(&[u8]) -> Option<T>,
) -> String {
    let mut found = BTreeSet::new();
    for line in LINES.lines() {
        let mut words = line.splitn(3, ' ');
        if words.next() != Some(kind) {
            continue;
        }
        let (hex, meaning) = (words.next().unwrap(), words.next().unwrap());
        let bytes = from_hex(hex);
        let value = read(&bytes).unwrap_or_else(|| panic!("can't be read any more: {line}"));
        assert_eq!(format!("{value:?}"), meaning, "{line}");
        assert_eq!(write(&value), bytes, "written differently: {line}");
        found.insert(variant(meaning));
    }
    let mut missing = String::new();
    for number in 0..=u8::MAX {
        // The numbers of the variants have no gaps.
        let Some((_, any)) = values(number, take).next() else {
            break;
        };
        if !found.contains(variant(&format!("{any:?}"))) {
            let (_, value) = values(number, take).max_by_key(|(it, _)| *it).unwrap();
            write!(missing, "{kind} ").unwrap();
            for byte in write(&value) {
                write!(missing, "{byte:02x}").unwrap();
            }
            writeln!(missing, " {value:?}").unwrap();
        }
    }
    missing
}

fn take<T: DeserializeOwned>(bytes: &mut &[u8]) -> Option<T> {
    let (value, rest) = postcard::take_from_bytes(bytes).ok()?;
    *bytes = rest;
    Some(value)
}

/// A type that is only stored inside of others.
fn inner<T: Debug + Serialize + DeserializeOwned>(kind: &str) -> String {
    let write = |value: &T| {
        let mut bytes = Vec::new();
        envelope::put(value, &mut bytes);
        bytes
    };
    check(kind, take::<T>, write, |mut bytes| take(&mut bytes))
}

fn in_key<T: Debug + Ordered>(kind: &str) -> String {
    let write = |value: &T| {
        let mut bytes = Vec::new();
        value.put(&mut bytes);
        bytes
    };
    check(kind, T::take, write, |mut bytes| T::take(&mut bytes))
}

fn write_record(record: &Record) -> Vec<u8> {
    let (rows, stamp) = (State::new(), (OwnerCount(3), Time(500)));
    let mut bytes = Vec::new();
    encode_record(&rows, stamp, record, &mut bytes).unwrap();
    bytes
}

#[test]
fn what_was_stored_once_keeps_its_meaning() {
    let row = |row: &Row| {
        let mut bytes = Vec::new();
        encode_row(row, &mut bytes);
        bytes
    };
    let read_record = |mut bytes: &[u8]| Some(decode_record(&State::new(), &mut bytes).ok()?.1);
    let missing = [
        check("Row", take, row, |bytes| decode_row(bytes).ok()),
        check("Record", take, write_record, read_record),
        inner::<Packed>("Packed"),
        in_key::<Key>("Key"),
        in_key::<Section>("Section"),
        in_key::<Part>("Part"),
        in_key::<Task>("Task"),
        in_key::<Due>("Due"),
        in_key::<Door>("DoorInKey"),
        in_key::<Place>("PlaceInKey"),
        in_key::<Sender>("SenderInKey"),
        inner::<Command>("Command"),
        inner::<AgentChange>("AgentChange"),
        inner::<Sender>("Sender"),
        inner::<Body>("Body"),
        inner::<BoundaryChange>("BoundaryChange"),
        inner::<Breach>("Breach"),
        inner::<CallState>("CallState"),
        inner::<Deed>("Deed"),
        inner::<Effect>("Effect"),
        inner::<Event>("Event"),
        inner::<Evidence>("Evidence"),
        inner::<Fate>("Fate"),
        inner::<Held>("Held"),
        inner::<Life>("Life"),
        inner::<Lock>("Lock"),
        inner::<Member>("Member"),
        inner::<OwnDoor>("OwnDoor"),
        inner::<NoCall>("NoCall"),
        inner::<Origin>("Origin"),
        inner::<Outcome>("Outcome"),
        inner::<Period>("Period"),
        inner::<Price>("Price"),
        inner::<Reason>("Reason"),
        inner::<Sending>("Sending"),
        inner::<Stage>("Stage"),
        inner::<StepResult>("StepResult"),
        inner::<StuckCause>("StuckCause"),
        inner::<BadAddress>("BadAddress"),
        inner::<Term>("Term"),
        inner::<Within>("Within"),
        inner::<WaitOn>("WaitOn"),
    ];
    let missing = missing.concat();
    assert!(missing.is_empty(), "formats.txt lacks:\n{missing}");
}

/// Rows with all that a step is packed against: a request, and events of a saved and of the next step.
fn open_turn(step: &Step) -> State {
    let rows = LINES.lines().filter_map(|line| {
        let hex = line.strip_prefix("Row ")?.split(' ').next()?;
        decode_row(&from_hex(hex)).ok()
    });
    let mut rows = rows.collect::<Vec<_>>().into_iter();
    let head = rows.find_map(|row| Agent::try_from(row).ok()).unwrap();
    let saved = rows.find_map(|row| SavedStep::try_from(row).ok()).unwrap();
    let call = EffectId {
        turn: step.turn,
        step: StepNumber(1),
        place: 0,
    };
    let answered = |text: &str| Event::Resolved {
        wait: call,
        tag: "ask".into(),
        outcome: Outcome::Answered(text.into()),
    };
    let turn = OpenTurn {
        code: CodeVersion(1),
        step: StepNumber(2),
        events: 1,
        ran: Micros(0),
        rebuilt: 0,
        saved: 0,
        written: 0,
        requests: 0,
        chain: 0,
        receiving: None,
        longest: Some(Longest { call, bytes: 0 }),
    };
    let head = Agent {
        turn: step.turn,
        stage: Stage::Open(turn),
        ..head
    };
    let request = ToolRequest {
        tool: "model".into(),
        address: "https://a".to_owned(),
        content: "The request before this one, ".into(),
    };
    let saved = SavedStep {
        events: vec![answered("the answer of a saved step, ")],
        ..saved
    };
    let queued = Queued {
        chain: 0,
        event: answered("and what came for this step."),
    };
    let rows = [
        (Part::Head, Row::from(head)),
        (Part::Request(call), Row::Request(request)),
        (Part::Step(step.turn, StepNumber(2)), Row::Step(saved)),
        (Part::Event(step.turn, 1), Row::Queued(queued)),
    ];
    let rows = rows.map(|(part, row)| (Key::Agent(step.agent, part), row));
    rows.into_iter().collect()
}

/// These lines are only read, since another version of zstd may pack the same differently.
#[test]
fn what_was_packed_once_can_be_unpacked() {
    let mut found = 0;
    let lines = LINES.lines();
    for line in lines.filter_map(|line| line.strip_prefix("PackedRecord ")) {
        let (hex, meaning) = line.split_once(' ').unwrap();
        let bytes = from_hex(hex);
        let (_, alone) = decode_record(&State::new(), &mut &*bytes).unwrap();
        let rows = match &alone {
            Record::Step(step) => open_turn(step),
            _ => State::new(),
        };
        let (_, record) = decode_record(&rows, &mut &*bytes).unwrap();
        assert_eq!(format!("{record:?}"), meaning, "{line}");
        found += 1;
    }
    assert_eq!(found, 2, "a step, and another record");
}

/// A peer can send a right checksum around anything.
#[test]
fn bytes_that_mean_nothing_are_an_error_and_no_panic() {
    let mut refused = 0;
    for line in LINES.lines() {
        // A record's length comes before its envelope.
        let (start, hex) = match line.split_once(' ') {
            Some(("Row", rest)) => (0, rest),
            Some(("Record", rest)) => (4, rest),
            _ => continue,
        };
        let bytes = from_hex(hex.split(' ').next().unwrap());
        for place in start + 8..bytes.len() {
            for byte in [0, 1, 2, 0x7f, 0x80, 0xff] {
                let mut other = bytes.clone();
                other[place] = byte;
                let checksum = crc32fast::hash(&other[start + 4..]);
                other[start..start + 4].copy_from_slice(&checksum.to_le_bytes());
                let is_refused = if start == 0 {
                    decode_row(&other).is_err()
                } else {
                    decode_record(&State::new(), &mut &*other).is_err()
                };
                refused += usize::from(is_refused);
            }
        }
    }
    assert!(refused > 500, "{refused}");
}

#[test]
fn limits_take_little_room_and_come_back_the_same() {
    let bytes = |limits: &Limits| {
        let mut bytes = Vec::new();
        envelope::put(limits, &mut bytes);
        bytes
    };
    assert_eq!(bytes(&Limits::NONE), [0; 6]);
    for number in [0, 1, u64::MAX - 1, u64::MAX] {
        let limits = Limits {
            day: Money(number),
            month: Money(number),
            all: Money(number),
            agents: number,
            bytes: number,
            steps: NonZeroU64::new(number).unwrap_or(NonZeroU64::MIN),
        };
        assert_eq!(take(&mut bytes(&limits).as_slice()), Some(limits));
    }
    let no_steps_at_all = [0, 0, 0, 0, 0, 1];
    assert_eq!(take::<Limits>(&mut no_steps_at_all.as_slice()), None);
}
