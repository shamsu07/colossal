//! Machines that get another release, one after the other, while agents are in the middle of their
//! turns.

use super::agents::{
    COUNTS, PROGRAM, Told, WRITES, heard, javascript, name, put_program, send, tell,
    with_javascript,
};
use super::machines::{ENGINE, Machines};
use super::people::{People, ask_one};
use super::provider::{
    AGAIN, ANSWER, address, begin, ends, in_javascript, let_through, patient_provider, program,
    put_tool, tool, wait_until_heard, writes_down,
};
use super::wire::{Outcome, Wish};
use super::{Needs, Test};

pub(crate) const TESTS: &[Test] = &[
    (
        "open_turns_go_on_with_another_adapter",
        Needs::Nothing,
        open_turns_go_on_with_another_adapter,
    ),
    (
        "open_turns_in_javascript_go_on_with_another_adapter",
        Needs::Engine,
        open_turns_in_javascript_go_on_with_another_adapter,
    ),
    (
        "an_open_turn_fails_only_if_another_engine_runs_it_otherwise",
        Needs::Nothing,
        an_open_turn_fails_only_if_another_engine_runs_it_otherwise,
    ),
];

/// Ends one machine after the other, and starts it with this engine once the others go on. This
/// program lets an agent write down what it hears.
fn upgrade(
    machines: &mut Machines,
    people: &mut People,
    (module, adapter): (&[u8], &str),
    writes: &str,
) {
    put_program(machines, people, PROGRAM, writes);
    let mut told = Told::new();
    let mut go_on = |machines: &mut Machines| {
        tell(machines, people, &mut told, 0);
        people.wait(machines);
    };
    machines.install(module, adapter);
    for id in machines.all() {
        machines.kill(id);
        go_on(machines);
        machines.begin(id);
        go_on(machines);
    }
    heard(machines, people, &told);
}

/// Has agents wait for the answers to their calls while the machines are upgraded.
fn wait_while_upgraded(
    machines: &mut Machines,
    to: (&[u8], &str),
    program: impl Fn(&str) -> String,
    writes: &str,
) {
    let (provider, gate) = patient_provider();
    let mut people = People::new(machines, 1);
    put_tool(machines, &mut people, AGAIN, tool(&provider, AGAIN));
    let text = program(&address(&provider, AGAIN));
    put_program(machines, &mut people, AGAIN, &text);
    let mut agents = Vec::new();
    for _ in 0..10 {
        begin(machines, &mut people, &mut agents, AGAIN);
    }
    people.wait(machines);
    wait_until_heard(&provider, 10);
    upgrade(machines, &mut people, to, writes);
    let_through(&gate, usize::MAX);
    assert_eq!(ends(machines, &mut people, &agents), [ANSWER; 10]);
}

fn open_turns_go_on_with_another_adapter() {
    let module = wat::parse_str(ENGINE).unwrap();
    // Its end stays in the memory behind each program.
    let adapter = "another adapter".repeat(100);
    let program = |address: &str| program(address, "");
    let mut machines = Machines::start(3);
    wait_while_upgraded(&mut machines, (&module, &adapter), program, COUNTS);
}

fn open_turns_in_javascript_go_on_with_another_adapter() {
    let (module, adapter) = javascript();
    let adapter = format!("{adapter}\nglobalThis.another = 'release';");
    let mut machines = with_javascript(3);
    wait_while_upgraded(&mut machines, (&module, &adapter), in_javascript, WRITES);
}

fn an_open_turn_fails_only_if_another_engine_runs_it_otherwise() {
    const SAME: &str = "same";
    let (provider, gate) = patient_provider();
    let mut machines = Machines::start(3);
    let mut people = People::new(&mut machines, 1);
    put_tool(&mut machines, &mut people, AGAIN, tool(&provider, AGAIN));
    let address = address(&provider, AGAIN);
    put_program(&mut machines, &mut people, AGAIN, &program(&address, ""));
    let call = format!(r#"{{"call":{{"tag":1,"method":"GET","url":"{address}","headers":[]}}}}"#);
    let same = writes_down(&call).replace('$', "0");
    put_program(&mut machines, &mut people, SAME, &same);
    let (mut agents, mut others) = (Vec::new(), Vec::new());
    for _ in 0..5 {
        begin(&mut machines, &mut people, &mut agents, AGAIN);
    }
    for agent in 1..=5 {
        others.push(agent);
        send(&mut machines, &mut people, (agent, SAME), "123456");
    }
    people.wait(&mut machines);
    wait_until_heard(&provider, 10);

    // It has no place in a program for what it was told.
    let engine = ENGINE.replace("$fill (i32.const 36)", "$fill (i32.const 0)");
    assert_ne!(engine, ENGINE);
    let module = wat::parse_str(engine).unwrap();
    let to = (&*module, "an adapter");
    upgrade(&mut machines, &mut people, to, COUNTS);
    let_through(&gate, usize::MAX);
    let told: Told = others.iter().map(|agent| (*agent, 1)).collect();
    let same = heard(&mut machines, &people, &told);
    assert_eq!(same, vec![vec![format!("\"000000{ANSWER}\"")]; 5]);

    // The answer that a failed turn hasn't seen begins the next one, which is the new engine's alone.
    let told: Told = agents.iter().map(|agent| (*agent, 1)).collect();
    let next = heard(&mut machines, &people, &told);
    assert_eq!(next, vec![vec![format!("\"$$$$$${ANSWER}\"")]; 5]);
    let rows = ask_one(&mut machines, 1, || Wish::Describe(name(agents[0])));
    let Outcome::Description(rows) = rows else {
        panic!("{rows:?}");
    };
    assert!(rows.contains("OtherEngine"), "{rows}");
}
