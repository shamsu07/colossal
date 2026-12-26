//! Agents on machines and workers that die: each message has to count exactly once.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use colossal_core::{BoundaryId, Command, Digest, Limits, Name, Setup};

use super::agreement::STILL;
use super::faults::{Faults, setting};
use super::machines::{Machines, PATIENCE};
use super::people::{People, ask_one};
use super::wire::{Outcome, Wish};
use super::{Needs, Test};

pub(crate) const TESTS: &[Test] = &[
    (
        "agents_hear_every_message_once_while_machines_and_workers_die",
        Needs::Nothing,
        agents_hear_every_message_once_while_machines_and_workers_die,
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
const AGENTS: u64 = 20;

/// What the agents were told, by their number.
type Told = BTreeMap<u64, Vec<String>>;

fn name(agent: u64) -> Name {
    Name(format!("agent {agent}"))
}

fn put_program(machines: &mut Machines, people: &mut People, text: &str) -> Name {
    let prepared = ask_one(machines, 1, || Wish::Prepare(text.to_owned()));
    let Outcome::Start(start) = prepared else {
        panic!("{prepared:?}");
    };
    let name = Name::from("program");
    let command = Command::PutProgram {
        boundary: BoundaryId::OUTERMOST,
        name: name.clone(),
        start,
        text: text.into(),
    };
    people.ask(machines, command);
    people.wait(machines);
    name
}

/// Sends messages to agents, which are made by the first one, while machines and workers die.
/// Returns what the agents were told.
fn send_while_all_goes_wrong(machines: &mut Machines, people: &mut People, program: &Name) -> Told {
    let mut told = Told::new();
    let mut last = 0;
    let mut faults = Faults::new(Duration::from_secs(setting("COLOSSAL_SECONDS", 15)));
    while faults.go_on(machines, people) {
        while people.open_count() < 20 {
            last += 1;
            let agent = last % AGENTS;
            let text = last.to_string();
            let command = Command::Message {
                boundary: BoundaryId::OUTERMOST,
                name: name(agent),
                text: text.clone().into(),
                otherwise_make: Some(Setup {
                    program: program.clone(),
                    limits: Limits::NONE,
                }),
            };
            people.ask(machines, command);
            told.entry(agent).or_default().push(text);
        }
        people.go_on(machines, Duration::from_millis(20));
    }
    people.wait(machines);
    println!(
        "{last} messages, {faults}, at most {:?} still",
        people.longest_wait
    );
    assert!(people.longest_wait < STILL);
    told
}

/// Waits until every machine says that this agent heard as much as it was told, and returns that.
fn heard(machines: &mut Machines, agent: u64, count: usize) -> Vec<String> {
    let start = Instant::now();
    let mut lists = Vec::new();
    for id in machines.all() {
        loop {
            let list = ask_one(machines, id, || Wish::ReadList {
                agent: name(agent),
                list: "heard".into(),
            });
            let Outcome::List(list) = list else {
                panic!("{list:?}");
            };
            if list.len() >= count {
                lists.push(list);
                break;
            }
            let have = list.len();
            assert!(
                start.elapsed() < PATIENCE,
                "agent {agent}: {have} of {count}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let first = lists.swap_remove(0);
    assert!(lists.iter().all(|list| *list == first));
    first
}

fn agents_hear_every_message_once_while_machines_and_workers_die() {
    let mut machines = Machines::start(3);
    let mut people = People::new(&mut machines, setting("COLOSSAL_SEED", 1));
    let program = put_program(&mut machines, &mut people, COUNTS);
    let told = send_while_all_goes_wrong(&mut machines, &mut people, &program);
    for (agent, told) in &told {
        heard(&mut machines, *agent, told.len());
    }
    // One that is heard twice may come late.
    for (agent, told) in &told {
        assert_eq!(heard(&mut machines, *agent, told.len()).len(), told.len());
    }
}

fn agents_in_javascript_hear_every_message_once() {
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("engine/target");
    let module = fs::read(target.join("engine.wasm")).unwrap();
    let adapter = fs::read_to_string(target.join("adapter.js")).unwrap();
    let mut machines = Machines::with_engine(3, &module, &adapter);
    let mut people = People::new(&mut machines, setting("COLOSSAL_SEED", 1));
    let program = put_program(&mut machines, &mut people, WRITES);
    let told = send_while_all_goes_wrong(&mut machines, &mut people, &program);
    for (agent, mut told) in told {
        let mut heard = heard(&mut machines, agent, told.len());
        // Two that were on their way at once may have come in any order.
        heard.sort_unstable();
        told.sort_unstable();
        assert_eq!(heard, told, "agent {agent}");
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
