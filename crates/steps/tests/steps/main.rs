//! Steps on real workers, with an engine that is made up. This program plays the workers too, when
//! a pool starts it with a worker's memory as a number. Otherwise it runs the tests.

#![expect(clippy::unwrap_used, reason = "tests may unwrap")]

use std::env;
use std::time::{Duration, Instant};

use colossal_core::testing::State;
use colossal_core::{
    AgentChange, AgentRef, Body, Command, Event, Key, Message, Micros, Part, Row, find_helper,
};
use colossal_node::Ran;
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
        "a_program_writes_to_the_helpers_that_it_names",
        a_program_writes_to_the_helpers_that_it_names,
    ),
    (
        "a_step_has_more_time_the_longer_its_turn_ran_before",
        a_step_has_more_time_the_longer_its_turn_ran_before,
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
    let program = site.add(MARK);
    let (agent, run) = site.agent(1, &program);
    let done = site.run(&run);
    assert_eq!(
        (done.log.agent, done.log.code),
        (agent, run.next.given.code)
    );
    assert_eq!(done.log.trouble, None);
    site.save(&run, done.ran);
    let value = row(&site.world.state, agent, Part::Value("ran".into()));
    assert_eq!(value, Some(&Row::Bytes(b"true".to_vec())));
}

fn a_program_writes_to_the_helpers_that_it_names() {
    let mut site = Site::new();
    let program = site.add(
        r#"{"status":"done","effects":[{"make":{"name":"h","message":"go"}},
            {"send":{"to":"h","message":"and then"}},{"send":{"to":"none","message":0}}]}"#,
    );
    let (agent, run) = site.agent(1, &program);
    let ran = site.run(&run).ran;
    site.save(&run, ran);
    let again =
        site.add(r#"{"status":"done","effects":[{"send":{"to":"h","message":"once more"}}]}"#);
    let run = site.next_turn(agent, &again);
    let ran = site.run(&run).ran;
    site.save(&run, ran);

    let state = &site.world.state;
    let helper = find_helper(state, agent, &"h".into()).unwrap().unwrap();
    let texts = state.iter().filter_map(|(key, row)| match (key, row) {
        (Key::Agent(to, Part::Inbox(_)), Row::Queued(queued)) if *to == helper => {
            match &queued.event {
                Event::Message(Message {
                    body: Body::Text(text),
                    ..
                }) => Some(String::from_utf8(text.clone()).unwrap()),
                other => panic!("{other:?}"),
            }
        }
        _ => None,
    });
    let texts: Vec<_> = texts.collect();
    assert_eq!(texts, [r#""go""#, r#""and then""#, r#""once more""#]);
}

fn a_program_reads_the_state_as_the_turn_found_it() {
    let mut site = Site::new();
    let write = site.add(
        r#"{"status":"done","effects":[{"set":{"name":"v","value":{"a":1}}},
            {"append":{"name":"l","items":[1,"b",3]}}]}"#,
    );
    let (agent, run) = site.agent(1, &write);
    let ran = site.run(&run).ran;
    site.save(&run, ran);
    for (asked, answer) in [
        (r#"{"value":"v"}"#, r#"{"a":1}"#),
        (r#"{"length":"l"}"#, "3"),
        (r#"{"length":"none"}"#, "0"),
        (r#"{"list":{"name":"l","from":1,"to":9}}"#, r#"["b",3]"#),
    ] {
        // Each turn writes to both, but is ended before that counts.
        let read = site.add(&format!("&?{asked}"));
        let first = site.next_turn(agent, &read);
        let second = site.second_step(&first, Micros(0));
        let done = site.run(&second);
        assert_eq!(done.log.lines, [answer]);
        let change = AgentChange::EndTurn(second.next.turn);
        let end = Command::Agent { agent, change };
        site.world.command(end).unwrap();
    }
}

fn a_step_has_more_time_the_longer_its_turn_ran_before() {
    let mut site = Site::new();
    let program = site.add("&@");
    let (_, first) = site.agent(1, &program);
    let second = site.second_step(&first, Micros(200_000));
    let begun = Instant::now();
    assert_eq!(site.run(&second).ran, Ran::Crashed);
    // It has 150 ms of its own, and gets a second try.
    assert!(begun.elapsed() >= 2 * Duration::from_millis(150 + 2 * 200));

    let program = site.add(r#"&?{"length":"l"}"#);
    let (_, first) = site.agent(2, &program);
    let second = site.second_step(&first, Micros(900_000));
    let Ran::Step { ran, .. } = site.run(&second).ran else {
        panic!("it didn't run");
    };
    // What the turn took before isn't the step's.
    assert_eq!(ran, Micros(0));
}

fn a_step_gets_its_time_and_memory_and_no_more() {
    let mut site = Site::new();
    for (id, (text, trouble)) in (1..).zip([("@", "processor time"), ("+", "unreachable")]) {
        let program = site.add(text);
        let (_, run) = site.agent(id, &program);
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
    let program = site.add("~");
    let (_, run) = site.agent(1, &program);
    let done = site.run(&run);
    assert_eq!(done.ran, Ran::Crashed);
    assert!(done.log.trouble.unwrap().contains("unreachable"));
    assert_eq!(done.log.lines, ["~"]);
}

fn nothing_comes_of_what_nobody_wants() {
    let mut site = Site::new();
    let program = site.add(MARK);
    let (ended, late) = site.agent(1, &program);
    let (_, run) = site.agent(2, &program);
    let ticket = site.steps.start(&site.world.state, &run).unwrap().unwrap();
    site.steps.forget(ticket);
    let running = site.steps.start(&site.world.state, &late).unwrap();
    // Its agent ends meanwhile, and nothing is left to make a record from.
    let change = AgentChange::End;
    let agent = ended;
    site.world
        .command(Command::Agent { agent, change })
        .unwrap();
    while site.world.wait() {}
    let done = site.wait();
    assert_eq!(Some(done.ticket), running);
    assert_eq!(done.ran, Ran::NotRun);
    // The next that is heard of is the next that somebody wants.
    assert!(matches!(site.run(&run).ran, Ran::Step { .. }));
}
