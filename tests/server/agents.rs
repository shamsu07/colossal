//! Agents on machines and workers that die: each message has to count exactly once.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};
use std::{fs, iter, thread};

use colossal::server::Probe;
use colossal_core::{BoundaryId, Command, Digest, Limits, Name, Setup};

use super::agreement::STILL;
use super::faults::{Faults, setting};
use super::machines::Machines;
use super::people::{People, ask_one, ask_within};
use super::wire::{Outcome, Wish};
use super::{Needs, Test};

pub(crate) const TESTS: &[Test] = &[
    (
        "agents_hear_every_message_once_while_machines_and_workers_die",
        Needs::Nothing,
        agents_hear_every_message_once_while_machines_and_workers_die,
    ),
    (
        "agents_wait_while_no_worker_starts",
        Needs::Nothing,
        agents_wait_while_no_worker_starts,
    ),
    (
        "an_agent_goes_from_turn_to_turn_without_a_pause",
        Needs::Nothing,
        an_agent_goes_from_turn_to_turn_without_a_pause,
    ),
    (
        "agents_in_javascript_hear_every_message_once",
        Needs::Engine,
        agents_in_javascript_hear_every_message_once,
    ),
    (
        "a_program_that_does_not_load_says_why",
        Needs::Nothing,
        a_program_that_does_not_load_says_why,
    ),
];

/// Writes down that it heard something. The engine that is made up can't say what.
pub(crate) const COUNTS: &str =
    r#"{"status":"done","effects":[{"append":{"name":"heard","items":[0]}}]}"#;
/// Writes down what it heard, once it has waited in the middle of its turn.
pub(crate) const WRITES: &str = r#"
process.getBuiltinModule("colossal").agent(async (message, { state }) => {
  await new Promise((resolve) => setTimeout(resolve, 5));
  state.list("heard").append(message);
});
"#;
/// Repeats what it hears.
pub(crate) const ECHO: &str =
    r#"process.getBuiltinModule("colossal").agent(async (message) => "you said: " + message);"#;
/// The name of the program that the agents here run.
pub(crate) const PROGRAM: &str = "program";

/// How many messages the agents were sent, by their number.
pub(crate) type Told = BTreeMap<u64, usize>;

pub(crate) fn name(agent: u64) -> Name {
    Name(format!("agent {agent}"))
}

pub(crate) fn put_program(machines: &mut Machines, people: &mut People, name: &str, text: &str) {
    let prepared = ask_one(machines, 1, || Wish::Prepare(text.to_owned()));
    let Outcome::Prepared(build) = prepared else {
        panic!("{prepared:?}");
    };
    let command = Command::PutProgram {
        boundary: BoundaryId::OUTERMOST,
        name: name.into(),
        build,
        text: text.into(),
    };
    people.ask(machines, command);
    people.wait(machines);
}

/// Sends a message to an agent, which is made with this program if it isn't there. Returns the number
/// of the request.
pub(crate) fn send(
    machines: &mut Machines,
    people: &mut People,
    (agent, program): (u64, &str),
    text: &str,
) -> u64 {
    let command = Command::Message {
        boundary: BoundaryId::OUTERMOST,
        name: name(agent),
        text: text.into(),
        otherwise_make: Some(Setup {
            program: program.into(),
            limits: Limits::NONE,
        }),
    };
    people.ask(machines, command)
}

/// Sends the agent its next message, which is the count of those before it. Returns the number of the
/// request.
pub(crate) fn tell(
    machines: &mut Machines,
    people: &mut People,
    told: &mut Told,
    agent: u64,
) -> u64 {
    let told = told.entry(agent).or_default();
    let request = send(machines, people, (agent, PROGRAM), &told.to_string());
    *told += 1;
    request
}

/// Sends messages while machines and workers die. Returns what the agents were told.
fn tell_while_all_goes_wrong(machines: &mut Machines, people: &mut People) -> Told {
    let mut told = Told::new();
    let mut last = 0;
    let mut faults = Faults::new(Duration::from_secs(setting("COLOSSAL_SECONDS", 15)));
    while faults.go_on(machines, people) {
        while people.open_count() < 20 {
            last += 1;
            tell(machines, people, &mut told, last % 20);
        }
        people.go_on(machines, Duration::from_millis(20));
    }
    people.wait(machines);
    let still = people.longest_wait;
    println!("{last} messages, {faults}, at most {still:?} still");
    assert!(still < STILL);
    told
}

/// Waits until each machine says that all agents have heard as much as they were sent. Returns what
/// each of them has in its list.
pub(crate) fn heard(machines: &mut Machines, people: &People, told: &Told) -> Vec<Vec<String>> {
    let told: Vec<_> = told.iter().collect();
    let mut heard = None;
    for id in machines.all() {
        let parts = told.chunks(1_000);
        let lists = parts.flat_map(|part| heard_by(machines, people, id, part));
        let lists: Vec<_> = lists.collect();
        let is_same = *heard.get_or_insert_with(|| lists.clone()) == lists;
        assert!(is_same, "machine {id} says something else");
    }
    heard.unwrap()
}

fn heard_by(
    machines: &mut Machines,
    people: &People,
    id: u16,
    told: &[(&u64, &usize)],
) -> Vec<Vec<String>> {
    let start = Instant::now();
    let patience = people.patience();
    loop {
        let outcome = ask_within(machines, id, patience, || Wish::ReadLists {
            agents: told.iter().map(|(agent, _)| name(**agent)).collect(),
            list: "heard".into(),
        });
        let Outcome::Lists(lists) = outcome else {
            panic!("{outcome:?}");
        };
        let missing = iter::zip(told, &lists).filter(|((_, count), list)| list.len() < **count);
        let missing: Vec<_> = missing.map(|((agent, _), _)| **agent).collect();
        if missing.is_empty() {
            return lists;
        }
        if start.elapsed() > patience {
            for agent in missing.iter().take(3) {
                let rows = ask_one(machines, id, || Wish::Describe(name(*agent)));
                eprintln!("{agent}: {rows:?}");
            }
            panic!("messages are missing to {missing:?}");
        }
        // Whoever asks more often keeps a machine awake that may have fallen asleep.
        thread::sleep(Duration::from_millis(500));
    }
}

/// Checks that each agent heard as many messages as it was sent.
fn check_counts(machines: &mut Machines, people: &People, told: &Told) {
    heard(machines, people, told);
    // One that is heard twice may come late.
    let heard = heard(machines, people, told).into_iter();
    assert!(heard.map(|list| list.len()).eq(told.values().copied()));
}

fn agents_hear_every_message_once_while_machines_and_workers_die() {
    let mut machines = Machines::start(3);
    let mut people = People::new(&mut machines, setting("COLOSSAL_SEED", 1));
    put_program(&mut machines, &mut people, PROGRAM, COUNTS);
    let told = tell_while_all_goes_wrong(&mut machines, &mut people);
    check_counts(&mut machines, &people, &told);
}

fn agents_wait_while_no_worker_starts() {
    let mut machines = Machines::start(1);
    let mut people = People::new(&mut machines, 1);
    put_program(&mut machines, &mut people, PROGRAM, COUNTS);
    machines.forbid_workers(1);
    machines.kill(1);
    machines.begin(1);
    let mut told = Told::new();
    // More than may wait for the start of their program.
    for agent in 0..1_500 {
        tell(&mut machines, &mut people, &mut told, agent);
    }
    people.wait(&mut machines);
    machines.allow_workers(1);
    // Now all of them are ready at once.
    machines.kill(1);
    machines.begin(1);
    check_counts(&mut machines, &people, &told);
}

fn an_agent_goes_from_turn_to_turn_without_a_pause() {
    let mut machines = Machines::start(1);
    let mut people = People::new(&mut machines, 1);
    put_program(&mut machines, &mut people, PROGRAM, COUNTS);
    let mut told = Told::new();
    let start = Instant::now();
    for _ in 0..300 {
        tell(&mut machines, &mut people, &mut told, 0);
    }
    check_counts(&mut machines, &people, &told);
    // If each turn waited for a tick, it would take 30 seconds.
    assert!(start.elapsed() < Duration::from_secs(20));
}

/// The real engine, and its adapter.
pub(crate) fn javascript() -> (Vec<u8>, String) {
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("engine/target");
    let module = fs::read(target.join("engine.wasm")).unwrap();
    let adapter = fs::read_to_string(target.join("adapter.js")).unwrap();
    (module, adapter)
}

pub(crate) fn with_javascript(count: u16) -> Machines {
    let (module, adapter) = javascript();
    Machines::with_engine(count, (&module, &adapter), &Probe::new())
}

fn agents_in_javascript_hear_every_message_once() {
    let mut machines = with_javascript(3);
    let mut people = People::new(&mut machines, setting("COLOSSAL_SEED", 1));
    put_program(&mut machines, &mut people, PROGRAM, WRITES);
    let told = tell_while_all_goes_wrong(&mut machines, &mut people);
    let heard = heard(&mut machines, &people, &told);
    for (count, mut heard) in iter::zip(told.values(), heard) {
        // Two that were on their way at once may have come in any order.
        heard.sort_unstable();
        let mut told: Vec<_> = (0..*count).map(|it| it.to_string()).collect();
        told.sort_unstable();
        assert_eq!(heard, told);
    }
}

fn a_program_that_does_not_load_says_why() {
    let mut machines = Machines::start(1);
    let mut prepare = |text: &str| ask_one(&mut machines, 1, || Wish::Prepare(text.to_owned()));
    let why = Outcome::Refused("! it throws".to_owned());
    assert_eq!(prepare("! it throws"), why);
    let Outcome::Prepared(build) = prepare(COUNTS) else {
        panic!("it doesn't load");
    };
    assert_ne!(build.start, Digest([0; 32]));
}
