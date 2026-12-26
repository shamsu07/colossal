//! Steps on real workers, with an engine that is made up. This program plays the workers too, when
//! a pool starts it with a worker's memory as a number. Otherwise it runs the tests.

#![expect(clippy::unwrap_used, reason = "tests may unwrap")]

use std::env;
use std::time::{Duration, Instant};

use colossal_core::testing::State;
use colossal_core::{
    AgentChange, AgentRef, Body, Command, Event, Key, Message, Part, Row, StepResult, helper_id,
};
use colossal_node::Ran;
use colossal_steps::testing::HOME;
use site::Site;

mod hostile;
mod site;
mod starts;

/// Its name, and what panics if it fails.
type Test = (&'static str, fn());

/// Writes down that it ran.
const MARK: &str = r#"{"status":"done","effects":[{"set":{"name":"ran","value":true}}]}"#;

const TESTS: &[Test] = &[
    ("a_step_becomes_a_record", a_step_becomes_a_record),
    (
        "a_step_writes_to_the_helper_that_it_makes",
        a_step_writes_to_the_helper_that_it_makes,
    ),
    (
        "a_program_reads_the_state_as_the_turn_found_it",
        a_program_reads_the_state_as_the_turn_found_it,
    ),
    (
        "a_step_gets_its_time_and_memory_and_no_more",
        a_step_gets_its_time_and_memory_and_no_more,
    ),
    (
        "a_step_that_breaks_its_worker_says_so",
        a_step_that_breaks_its_worker_says_so,
    ),
    (
        "nothing_comes_of_what_nobody_wants",
        nothing_comes_of_what_nobody_wants,
    ),
];

fn main() {
    let is_worker = env::args()
        .nth(1)
        .is_some_and(|it| it.parse::<u64>().is_ok());
    if is_worker {
        // The pool sees the process end.
        let _ = colossal_worker::serve();
        return;
    }
    for (name, test) in TESTS.iter().chain(starts::TESTS).chain(hostile::TESTS) {
        test();
        println!("test {name} ... ok");
    }
}

fn row(state: &State, agent: AgentRef, part: Part) -> Option<&Row> {
    state.get(&Key::Agent(agent, part))
}

fn a_step_becomes_a_record() {
    let mut site = Site::new();
    let code = site.add(MARK);
    let (agent, run) = site.agent(1, code);
    let done = site.run(&run);
    assert_eq!((done.log.agent, done.log.code), (agent, code));
    assert_eq!(done.log.trouble, None);
    site.save(&run, done.ran);
    let value = row(&site.world.state, agent, Part::Value("ran".into()));
    assert_eq!(value, Some(&Row::Bytes(b"true".to_vec())));
}

fn a_step_writes_to_the_helper_that_it_makes() {
    let mut site = Site::new();
    let code = site.add(
        r#"{"status":"done","effects":[{"make":{"name":"h","message":"go"}},
            {"send":{"to":"h","message":"and then"}},{"send":{"to":"none","message":0}}]}"#,
    );
    let (agent, run) = site.agent(1, code);
    let ran = site.run(&run).ran;
    site.save(&run, ran);
    let state = &site.world.state;
    let helper = helper_id(state, agent, &"h".into()).unwrap();
    let texts = state.iter().filter_map(|(key, row)| match (key, row) {
        (Key::Agent(to, Part::Inbox(_) | Part::Late(_) | Part::Event(..)), Row::Queued(queued)) => {
            Some((to.id, &queued.event))
        }
        _ => None,
    });
    let events: Vec<_> = texts.collect();
    let is_text = |event: &Event, right: &[u8]| {
        matches!(
            event,
            Event::Message(Message { body: Body::Text(text), .. }) if text == right
        )
    };
    let to_helper = events.iter().filter(|(to, _)| *to == helper);
    let to_helper: Vec<_> = to_helper.map(|(_, event)| *event).collect();
    let [first, second] = to_helper[..] else {
        panic!("{events:?}");
    };
    assert!(is_text(first, br#""go""#) && is_text(second, br#""and then""#));
    let returned =
        |(to, event): &(_, &Event)| *to == agent.id && matches!(event, Event::Returned { .. });
    assert_eq!(events.iter().filter(|event| returned(event)).count(), 1);
}

fn a_program_reads_the_state_as_the_turn_found_it() {
    let mut site = Site::new();
    let write = site.add(
        r#"{"status":"done","effects":[{"set":{"name":"v","value":{"a":1}}},
            {"append":{"name":"l","items":[1,"b",3]}}]}"#,
    );
    let (agent, run) = site.agent(1, write);
    let ran = site.run(&run).ran;
    site.save(&run, ran);
    for (asked, answer) in [
        (r#"{"value":"v"}"#, r#"{"a":1}"#),
        (r#"{"length":"l"}"#, "3"),
        (r#"{"length":"none"}"#, "0"),
        (r#"{"list":{"name":"l","from":1,"to":9}}"#, r#"["b",3]"#),
    ] {
        let read = site.add(&format!("?{asked}"));
        let change = AgentChange::Upgrade(read);
        site.world
            .command(Command::Agent { agent, change })
            .unwrap();
        let text = b"1".to_vec();
        let message = Command::Message {
            boundary: HOME,
            name: "1".into(),
            text,
            otherwise_make: None,
        };
        site.world.command(message).unwrap();
        let run = site.world.next_run(agent).unwrap();
        let done = site.run(&run);
        assert_eq!(done.log.lines, [answer]);
        site.save(&run, done.ran);
    }
}

fn a_step_gets_its_time_and_memory_and_no_more() {
    let mut site = Site::new();
    for (id, (text, trouble)) in (1..).zip([("@", "processor time"), ("+", "unreachable")]) {
        let code = site.add(text);
        let (_, run) = site.agent(id, code);
        let begun = Instant::now();
        let done = site.run(&run);
        assert_eq!(done.ran, Ran::Crashed);
        let why = done.log.trouble.unwrap();
        assert!(why.contains(trouble), "{why}");
        // Twice, on a busy machine.
        assert!(begun.elapsed() < Duration::from_secs(8));
    }
}

fn a_step_that_breaks_its_worker_says_so() {
    let mut site = Site::new();
    let code = site.add("~");
    let (_, run) = site.agent(1, code);
    let done = site.run(&run);
    assert_eq!(done.ran, Ran::Crashed);
    assert!(done.log.trouble.unwrap().contains("unreachable"));
}

fn nothing_comes_of_what_nobody_wants() {
    let mut site = Site::new();
    let code = site.add(MARK);
    let (ended, late) = site.agent(1, code);
    let (_, run) = site.agent(2, code);
    let ticket = site.steps.start(&site.world.state, &run).unwrap().unwrap();
    site.steps.forget(ticket);
    let running = site.steps.start(&site.world.state, &late).unwrap();
    // An agent that ends while its step runs leaves nothing to make a record from.
    let change = AgentChange::End;
    let agent = ended;
    site.world
        .command(Command::Agent { agent, change })
        .unwrap();
    let done = site.wait();
    assert_eq!(Some(done.ticket), running);
    assert!(!matches!(
        done.ran,
        Ran::Step {
            result: StepResult::Open(_),
            ..
        }
    ));
    assert!(site.steps.take_done().is_empty());
}
