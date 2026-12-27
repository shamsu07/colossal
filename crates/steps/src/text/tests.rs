use std::iter::successors;

use colossal_core::{
    AgentId, AgentRef, BadAddress, BoundaryId, Caller, CodeVersion, Digest, EffectId, Given,
    Listing, Micros, Money, NoCall, Place, RecordNumber, RequestId, Seed, Short, StepNumber, Term,
    Time, TurnNumber, Waiting,
};
use colossal_gateway::{Refusal, Response};

use super::*;

/// Each line has a name, and the text of an event. A line may never change: some turn may have been
/// told it, and has to be told the same when it runs again.
const EXAMPLES: &str = include_str!("examples.txt");

fn agent(id: u128) -> AgentRef {
    AgentRef {
        id: AgentId(id),
        birth: RecordNumber(9),
    }
}

fn effect(turn: u64) -> EffectId {
    EffectId {
        turn: TurnNumber(turn),
        step: StepNumber(1),
        place: 0,
    }
}

fn input(step: u32, events: Vec<Event>) -> Input {
    Input {
        agent: agent(0xa0),
        turn: TurnNumber(12),
        step: StepNumber(step),
        given: Given {
            code: CodeVersion(3),
            time: Time(1_766_620_800_000),
            seed: Seed([7; 32]),
            left: colossal_core::Left {
                money: Money(2_500_000_000),
                bytes: 1_000,
                time: Micros(900_000),
                steps: 1,
                writes: 1,
            },
            waits: Vec::new(),
        },
        events,
        start: (step == 1).then(|| Start {
            values: Listing {
                first: Vec::new(),
                complete: true,
            },
            lists: Listing {
                first: Vec::new(),
                complete: true,
            },
        }),
    }
}

fn texts(input: &Input) -> Vec<String> {
    super::input(input).unwrap().events
}

fn message(from: Origin, body: Body) -> Message {
    Message { from, body }
}

fn outside(body: &[u8]) -> Message {
    let request = RequestId {
        made: Time(5),
        nonce: 6,
    };
    let caller = Caller {
        home: BoundaryId(5_120),
        number: RecordNumber(7),
    };
    let from = Origin::Outside(caller, request);
    message(from, Body::Text(body.to_vec()))
}

fn resolved(wait: &Wait, outcome: Outcome) -> Event {
    Event::Resolved {
        wait: effect(12),
        tag: wait.into(),
        outcome,
    }
}

fn call(outcome: Outcome) -> Event {
    resolved(&Wait::Call(Tag::Number(3)), outcome)
}

fn answer(answer: &Answer) -> Event {
    call(Outcome::Answered(answer.encode()))
}

fn response(body: &[u8]) -> Event {
    answer(&Answer::Response(Response {
        status: 200,
        headers: vec![("content-type".to_owned(), "caf\u{e9}".to_owned())],
        body: body.to_vec(),
    }))
}

fn messages() -> Vec<(&'static str, Event)> {
    let other = Origin::Agent(agent(0xb1));
    let helper = Origin::Helper(agent(0xb1), "the \"h\"".into());
    let returned = |to| Event::Returned { to };
    vec![
        (
            "json",
            Event::Message(outside(br#" {"ask":[1.50, "\u00e9"]} "#)),
        ),
        ("words", Event::Message(outside(b"no \"JSON\""))),
        ("no-words", Event::Message(outside(b"\xff"))),
        (
            "agent",
            Event::Message(message(other, Body::Text(b"1".to_vec()))),
        ),
        (
            "helper-failed",
            Event::Message(message(helper.clone(), Body::HelperFailed(TurnNumber(4)))),
        ),
        (
            "helper",
            Event::Message(message(helper, Body::Text(b"1".to_vec()))),
        ),
        ("returned", returned(Recipient::Agent(AgentId(0xb1)))),
        ("returned-helper", returned(Recipient::Helper("h".into()))),
    ]
}

fn ends() -> Vec<(&'static str, Event)> {
    let named = || Tag::Name("the \"boss\"".to_owned());
    let receive = Wait::Receive(Tag::Number(4));
    let failed = Body::HelperFailed(TurnNumber(4));
    let failed = message(Origin::Helper(agent(0xb1), "h".into()), failed);
    vec![
        ("response", response("caf\u{e9}".as_bytes())),
        ("response-bytes", response(&[0xff, 0])),
        ("too-long", answer(&Answer::TooLong)),
        ("too-large", call(Outcome::TooLarge)),
        ("unreadable", call(Outcome::Answered(vec![9]))),
        ("failed", call(Outcome::Failed)),
        ("timed-out", resolved(&receive, Outcome::TimedOut)),
        ("unknown", call(Outcome::Unknown)),
        (
            "said",
            resolved(&Wait::Ask(named()), Outcome::Answered(b"\"yes\"".to_vec())),
        ),
        (
            "received",
            resolved(&receive, Outcome::Received(outside(b"[1]"))),
        ),
        (
            "received-failed",
            resolved(&receive, Outcome::Received(failed)),
        ),
        ("fired", resolved(&Wait::Timer(named()), Outcome::Fired)),
    ]
}

/// Every reason for a call that didn't go out. A new one doesn't compile until it is here.
fn refusals() -> Vec<Event> {
    let addresses = successors(Some(BadAddress::TooLong), |last| match last {
        BadAddress::TooLong => Some(BadAddress::Scheme),
        BadAddress::Scheme => Some(BadAddress::Host),
        BadAddress::Host => Some(BadAddress::Port),
        BadAddress::Port => Some(BadAddress::Path),
        BadAddress::Path => Some(BadAddress::Query),
        BadAddress::Query => None,
    });
    let terms = successors(Some(Term::Sending), |last| match last {
        Term::Sending => Some(Term::Money),
        Term::Money => Some(Term::Room),
        Term::Room => Some(Term::Time),
        Term::Time => None,
    });
    let others = successors(Some(NoCall::NoTool), |last| match last {
        NoCall::NoTool => Some(NoCall::SeveralTools),
        NoCall::SeveralTools => Some(NoCall::UnknownTool),
        NoCall::UnknownTool => Some(NoCall::OtherAddress),
        NoCall::OtherAddress => Some(NoCall::NotAccepted),
        NoCall::NotAccepted => Some(NoCall::NotAllowed),
        NoCall::NotAllowed => Some(NoCall::SaidNo),
        NoCall::SaidNo | NoCall::BadAddress(_) | NoCall::TooMuch(_) => None,
    });
    let core = addresses.map(NoCall::BadAddress);
    let core = core.chain(terms.map(NoCall::TooMuch)).chain(others);
    let gateway = successors(Some(Refusal::Unreadable), |last| match last {
        Refusal::Unreadable => Some(Refusal::NotCovered),
        Refusal::NotCovered => Some(Refusal::Body),
        Refusal::Body => Some(Refusal::Network),
        Refusal::Network => Some(Refusal::NoKey),
        Refusal::NoKey => None,
    });
    let core = core.map(|why| call(Outcome::Refused(why)));
    core.chain(gateway.map(|why| answer(&Answer::Refused(why))))
        .collect()
}

fn without_money() -> impl Iterator<Item = Event> {
    let levels = [Place::Boundary(BoundaryId(8)), Place::Agent(agent(0xa0))];
    levels.into_iter().flat_map(|level| {
        let shorts = Period::ALL.map(|period| Short { level, period });
        shorts.map(|short| call(Outcome::NoMoney(short)))
    })
}

/// The first step of a turn, with all that it can come with.
fn beginning() -> Input {
    let waiting = |wait: &Wait| Waiting {
        wait: effect(11),
        tag: wait.into(),
    };
    let named = |wait: fn(Tag) -> Wait| waiting(&wait(Tag::Name("w".to_owned())));
    let mut input = input(1, vec![Event::Message(outside(b"0"))]);
    let start = input.start.as_mut().unwrap();
    start.values.first = vec![
        ("a".into(), b"{\"b\": 1}".to_vec()),
        ("\u{e9}".into(), b"null".to_vec()),
    ];
    start.lists.first = vec![("talk".into(), 41)];
    start.lists.complete = false;
    input.given.waits = vec![
        named(Wait::Call),
        named(Wait::Ask),
        named(Wait::Receive),
        named(Wait::Timer),
        waiting(&Wait::Call(Tag::Number(1))),
    ];
    input
}

fn examples() -> Vec<String> {
    let mut plain = beginning();
    let start = plain.start.as_mut().unwrap();
    start.values.first.clear();
    start.lists.first.clear();
    start.lists.complete = true;
    plain.given.waits.clear();
    // Not quite none, since something was spent.
    plain.given.left.money = Money(u64::MAX - 5);
    let mut examples = vec![("turn", beginning()), ("turn-of-a-new-agent", plain)];
    let events = messages().into_iter().chain(ends());
    let events = events
        .chain(refusals().into_iter().map(|event| ("refused", event)))
        .chain(without_money().map(|event| ("no-money", event)));
    examples.extend(events.map(|(name, event)| (name, input(2, vec![event]))));
    let lines = examples.iter().map(|(name, input)| {
        let texts = texts(input);
        format!("{name} {}", texts[0])
    });
    lines.collect()
}

#[test]
fn every_text_is_as_it_always_was() {
    let known: Vec<&str> = EXAMPLES.lines().collect();
    let examples = examples();
    let changed: Vec<&String> = examples
        .iter()
        .filter(|line| !known.contains(&line.as_str()))
        .collect();
    assert!(changed.is_empty(), "not in examples.txt:\n{}", {
        let lines: Vec<&str> = changed.iter().map(|line| line.as_str()).collect();
        lines.join("\n")
    });
    assert_eq!(known.len(), examples.len(), "examples.txt has others");
}

#[test]
fn a_turn_begins_with_one_event_and_goes_on_with_all_that_came() {
    let two = || vec![Event::Message(outside(b"1")), call(Outcome::Failed)];
    let first = texts(&input(1, two()));
    assert_eq!(first.len(), 1);
    assert!(first[0].contains(r#""turn":{"number":12"#));
    let later = texts(&input(2, two()));
    assert_eq!(later.len(), 2);
    assert!(later.iter().all(|text| !text.contains(r#""turn""#)));
}

#[test]
fn the_past_keeps_its_times_seeds_and_digests() {
    let mut past = input(1, vec![Event::Message(outside(b"1"))]);
    past.given.time = Time(1);
    let next = input(2, vec![call(Outcome::Failed)]);
    let digest = Digest([4; 32]);
    let run = Run {
        past: vec![(past.clone(), digest)],
        next: next.clone(),
    };
    let turn = turn(&run).unwrap();
    assert_eq!(turn.past, [(super::input(&past).unwrap(), digest)]);
    assert_eq!(turn.past[0].0.time, Time(1));
    assert_eq!(turn.next, super::input(&next).unwrap());
}

#[test]
fn a_wait_that_no_program_asked_for_is_damage() {
    let wait = Event::Resolved {
        wait: effect(12),
        tag: "timer".into(),
        outcome: Outcome::Fired,
    };
    let answer = resolved(&Wait::Timer(Tag::Number(1)), Outcome::Answered(Vec::new()));
    for event in [wait, answer] {
        let error = super::input(&input(2, vec![event])).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}
