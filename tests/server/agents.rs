//! Agents on machines and workers that die: each message has to count exactly once.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};
use std::{fs, iter, thread};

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
const COUNTS: &str = r#"{"status":"done","effects":[{"append":{"name":"heard","items":[0]}}]}"#;
/// Writes down what it heard, once it has waited in the middle of its turn.
const WRITES: &str = r#"
process.getBuiltinModule("colossal").agent(async (message, { state }) => {
  await new Promise((resolve) => setTimeout(resolve, 5));
  state.list("heard").append(message);
});
"#;
/// The name of the program that all agents run.
const PROGRAM: &str = "program";

/// What the agents were told, by their number.
type Told = BTreeMap<u64, Vec<String>>;

fn name(agent: u64) -> Name {
    Name(format!("agent {agent}"))
}

fn put_program(machines: &mut Machines, people: &mut People, text: &str) {
    let prepared = ask_one(machines, 1, || Wish::Prepare(text.to_owned()));
    let Outcome::Start(start) = prepared else {
        panic!("{prepared:?}");
    };
    let command = Command::PutProgram {
        boundary: BoundaryId::OUTERMOST,
        name: PROGRAM.into(),
        start,
        text: text.into(),
    };
    people.ask(machines, command);
    people.wait(machines);
}

/// Sends the agent its next message. The first one makes it.
fn tell(machines: &mut Machines, people: &mut People, told: &mut Told, agent: u64) {
    let told = told.entry(agent).or_default();
    let text = format!("{}", told.len());
    let command = Command::Message {
        boundary: BoundaryId::OUTERMOST,
        name: name(agent),
        text: text.clone().into(),
        otherwise_make: Some(Setup {
            program: PROGRAM.into(),
            limits: Limits::NONE,
        }),
    };
    people.ask(machines, command);
    told.push(text);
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

/// Waits until each machine says that all agents heard as much as they were told. Returns what each
/// of them heard.
fn heard(machines: &mut Machines, people: &People, told: &Told) -> Vec<Vec<String>> {
    let start = Instant::now();
    let patience = people.patience();
    let agents: Vec<_> = told.keys().map(|agent| name(*agent)).collect();
    let counts: Vec<_> = told.values().map(Vec::len).collect();
    let mut heard = None;
    for id in machines.all() {
        let lists = loop {
            let outcome = ask_within(machines, id, patience, || Wish::ReadLists {
                agents: agents.clone(),
                list: "heard".into(),
            });
            let Outcome::Lists(lists) = outcome else {
                panic!("{outcome:?}");
            };
            let missing: usize = iter::zip(&counts, &lists)
                .map(|(count, list)| count.saturating_sub(list.len()))
                .sum();
            if missing == 0 {
                break lists;
            }
            assert!(start.elapsed() < patience, "{missing} messages are missing");
            // Whoever asks more often keeps a machine awake that may have fallen asleep.
            thread::sleep(Duration::from_millis(500));
        };
        assert_eq!(*heard.get_or_insert_with(|| lists.clone()), lists);
    }
    heard.unwrap()
}

/// Checks that each agent heard as many messages as it was told.
fn check_counts(machines: &mut Machines, people: &People, told: &Told) {
    heard(machines, people, told);
    // One that is heard twice may come late.
    let heard = heard(machines, people, told)
        .into_iter()
        .map(|list| list.len());
    assert!(heard.eq(told.values().map(Vec::len)));
}

fn agents_hear_every_message_once_while_machines_and_workers_die() {
    let mut machines = Machines::start(3);
    let mut people = People::new(&mut machines, setting("COLOSSAL_SEED", 1));
    put_program(&mut machines, &mut people, COUNTS);
    let told = tell_while_all_goes_wrong(&mut machines, &mut people);
    check_counts(&mut machines, &people, &told);
}

fn agents_wait_while_no_worker_starts() {
    let mut machines = Machines::start(1);
    let mut people = People::new(&mut machines, 1);
    put_program(&mut machines, &mut people, COUNTS);
    machines.forbid_workers();
    machines.kill(1);
    machines.begin(1);
    let mut told = Told::new();
    // More than may wait for the start of their program.
    for agent in 0..1_500 {
        tell(&mut machines, &mut people, &mut told, agent);
    }
    people.wait(&mut machines);
    machines.allow_workers();
    // Now all of them are ready at once.
    machines.kill(1);
    machines.begin(1);
    check_counts(&mut machines, &people, &told);
}

fn an_agent_goes_from_turn_to_turn_without_a_pause() {
    let mut machines = Machines::start(1);
    let mut people = People::new(&mut machines, 1);
    put_program(&mut machines, &mut people, COUNTS);
    let mut told = Told::new();
    let start = Instant::now();
    for _ in 0..300 {
        tell(&mut machines, &mut people, &mut told, 0);
    }
    check_counts(&mut machines, &people, &told);
    // If each turn waited for a tick, it would take 30 seconds.
    assert!(start.elapsed() < Duration::from_secs(10));
}

fn agents_in_javascript_hear_every_message_once() {
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("engine/target");
    let module = fs::read(target.join("engine.wasm")).unwrap();
    let adapter = fs::read_to_string(target.join("adapter.js")).unwrap();
    let mut machines = Machines::with_engine(3, &module, &adapter);
    let mut people = People::new(&mut machines, setting("COLOSSAL_SEED", 1));
    put_program(&mut machines, &mut people, WRITES);
    let told = tell_while_all_goes_wrong(&mut machines, &mut people);
    for (mut told, mut heard) in
        iter::zip(told.values().cloned(), heard(&mut machines, &people, &told))
    {
        // Two that were on their way at once may have come in any order.
        heard.sort_unstable();
        told.sort_unstable();
        assert_eq!(heard, told);
    }
}

fn a_program_that_does_not_load_says_why() {
    let mut machines = Machines::start(1);
    let mut prepare = |text: &str| ask_one(&mut machines, 1, || Wish::Prepare(text.to_owned()));
    let why = Outcome::Refused("! it throws".to_owned());
    assert_eq!(prepare("! it throws"), why);
    let Outcome::Start(start) = prepare(COUNTS) else {
        panic!("it doesn't load");
    };
    assert_ne!(start, Digest([0; 32]));
}
