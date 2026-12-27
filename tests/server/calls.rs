//! Calls to a provider that the test plays, from agents on machines whose gateways die too.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{fs, thread};

use colossal_core::{BoundaryId, Command, Millis, Money, Price, Sending, Tool};
use colossal_gateway::testing::{Provider, Then, response};

use super::agents::{heard, put_program, send, with_javascript};
use super::agreement::STILL;
use super::faults::{Faults, setting};
use super::machines::{Child, Machines, PATIENCE};
use super::people::People;
use super::{Needs, Test};

pub(crate) const TESTS: &[Test] = &[
    (
        "calls_go_out_as_often_as_they_may_while_everything_dies",
        Needs::Nothing,
        calls_go_out_as_often_as_they_may_while_everything_dies,
    ),
    (
        "calls_in_javascript_go_out_as_often_as_they_may",
        Needs::Engine,
        calls_in_javascript_go_out_as_often_as_they_may,
    ),
    (
        "a_provider_that_wants_a_pause_gets_it",
        Needs::Nothing,
        a_provider_that_wants_a_pause_gets_it,
    ),
    (
        "a_gateway_that_dies_loses_only_the_calls_that_it_had_room_for",
        Needs::Nothing,
        a_gateway_that_dies_loses_only_the_calls_that_it_had_room_for,
    ),
    (
        "a_machine_that_lost_the_lead_sends_nothing_that_waited",
        Needs::Nothing,
        a_machine_that_lost_the_lead_sends_nothing_that_waited,
    ),
    (
        "calls_wait_while_no_gateway_starts",
        Needs::Nothing,
        calls_wait_while_no_gateway_starts,
    ),
    (
        "a_machine_waits_until_its_old_gateways_are_gone",
        Needs::Nothing,
        a_machine_waits_until_its_old_gateways_are_gone,
    ),
];

/// The tools, which are also the last part of their addresses and the programs that use them. With
/// one of them a call goes out at most once, and with the other until there is an answer.
const ONCE: &str = "once";
const AGAIN: &str = "again";
/// What the provider says, and how calls end that it didn't answer, in as many characters.
const ANSWER: &str = "answer";
const FAILED: &str = "failed";
const UNKNOWN: &str = "nknown";
const TIMED_OUT: &str = "medOut";

/// Asks the tool at `address` for its message, and writes down both that and how the call ended.
fn program(address: &str, terms: &str) -> String {
    let call = format!(
        r#"{{"call":{{"tag":1,"method":"GET","url":"{address}/$$$$$$","headers":[]{terms}}}}}"#
    );
    let list = r#"{"append":{"name":"heard","items":["$$$$$$%%%%%%"]}}"#;
    format!(
        r#"*{{"status":"open","effects":[{call}]}}
{{"status":"done","effects":[{list}]}}"#
    )
}

fn in_javascript(address: &str) -> String {
    format!(
        r#"
process.getBuiltinModule("colossal").agent(async (message, {{ state }}) => {{
  let end;
  try {{
    end = await (await fetch("{address}/" + message)).text();
  }} catch (error) {{
    end = error.cause.code;
  }}
  state.list("heard").append(message + end.slice(-6));
}});
"#
    )
}

fn address(provider: &Provider, tool: &str) -> String {
    format!("http://{}/{tool}", provider.address)
}

fn put_tool(machines: &mut Machines, people: &mut People, provider: &Provider, name: &str) {
    let (sending, patience) = if name == AGAIN {
        (Sending::Repeat, Millis(3_600_000))
    } else {
        // An agent hears only then that nobody knows what became of its call.
        (Sending::Once, Millis(20_000))
    };
    let tool = Tool {
        address: address(provider, name).parse().unwrap(),
        key: None,
        sending,
        price: Price::Fixed(Money(1)),
        room: 1_000,
        patience,
        ask_first: false,
    };
    let command = Command::PutTool {
        boundary: BoundaryId::OUTERMOST,
        name: name.into(),
        tool,
    };
    people.ask(machines, command);
    people.wait(machines);
}

/// Puts both tools and a program for each.
fn put_both(
    machines: &mut Machines,
    people: &mut People,
    provider: &Provider,
    program: impl Fn(&str) -> String,
) {
    for name in [ONCE, AGAIN] {
        put_tool(machines, people, provider, name);
        put_program(machines, people, name, &program(&address(provider, name)));
    }
}

/// Has a new agent run this program, which makes one call. Its message is its own number, which has
/// six digits.
fn begin(machines: &mut Machines, people: &mut People, agents: &mut Vec<u64>, program: &str) {
    let agent = 100_001 + u64::try_from(agents.len()).unwrap();
    assert!(agent < 1_000_000);
    agents.push(agent);
    send(machines, people, (agent, program), &agent.to_string());
}

/// How each agent's call ended, as each machine says.
fn ends(machines: &mut Machines, people: &mut People, agents: &[u64]) -> Vec<String> {
    people.wait(machines);
    let told = agents.iter().map(|agent| (*agent, 1)).collect();
    let lists = heard(machines, people, &told);
    let ends = agents.iter().zip(lists).map(|(agent, list)| {
        let [end] = &list[..] else {
            panic!("{agent} heard {list:?}");
        };
        let end = end.trim_matches('"').strip_prefix(&agent.to_string());
        end.unwrap().to_owned()
    });
    ends.collect()
}

/// How often the provider was asked for each agent's message.
fn asked(provider: &Provider) -> BTreeMap<u64, usize> {
    let mut asked = BTreeMap::new();
    for (_, request) in provider.heard() {
        *asked.entry(agent_of(&request)).or_default() += 1;
    }
    asked
}

fn agent_of(request: &str) -> u64 {
    let path = request.split(' ').nth(1).unwrap();
    path.rsplit('/').next().unwrap().parse().unwrap()
}

/// One that takes a moment to answer.
fn slow_provider() -> Provider {
    Provider::new(|request, stream| {
        thread::sleep(Duration::from_millis(agent_of(request) % 40));
        // The gateway may be gone.
        let _ = stream.write_all(response(200, "", ANSWER).as_bytes());
        Then::Keep
    })
}

fn call_while_all_goes_wrong(machines: &mut Machines, program: impl Fn(&str) -> String) {
    let provider = slow_provider();
    let mut people = People::new(machines, setting("COLOSSAL_SEED", 1));
    put_both(machines, &mut people, &provider, program);
    let mut agents = Vec::new();
    let mut faults = Faults::new(Duration::from_secs(setting("COLOSSAL_SECONDS", 15)));
    while faults.go_on(machines, &mut people) {
        while people.open_count() < 10 {
            let name = [ONCE, AGAIN][agents.len() % 2];
            begin(machines, &mut people, &mut agents, name);
        }
        people.go_on(machines, Duration::from_millis(20));
    }
    let ends = ends(machines, &mut people, &agents);
    assert!(people.longest_wait < STILL);
    let asked = asked(&provider);
    let mut counts: BTreeMap<_, usize> = BTreeMap::new();
    for (index, (agent, end)) in agents.iter().zip(&ends).enumerate() {
        let name = [ONCE, AGAIN][index % 2];
        *counts.entry((name, &**end)).or_default() += 1;
        let times = asked.get(agent).copied().unwrap_or_default();
        let is_right = match (name, &**end) {
            (AGAIN, ANSWER) => times >= 1,
            (ONCE, ANSWER) => times == 1,
            (ONCE, FAILED | TIMED_OUT) => times == 0,
            (ONCE, UNKNOWN) => times <= 1,
            _ => false,
        };
        assert!(is_right, "{name} {agent} went out {times} times: {end}");
    }
    println!("{counts:?}, {faults}");
    assert!(counts[&(ONCE, ANSWER)] > 0 && counts[&(AGAIN, ANSWER)] > 0);
}

fn calls_go_out_as_often_as_they_may_while_everything_dies() {
    call_while_all_goes_wrong(&mut Machines::start(3), |address| program(address, ""));
}

fn calls_in_javascript_go_out_as_often_as_they_may() {
    call_while_all_goes_wrong(&mut with_javascript(3), in_javascript);
}

fn a_provider_that_wants_a_pause_gets_it() {
    const PAUSE: Duration = Duration::from_secs(3);
    let times = Arc::new(Mutex::new(BTreeMap::new()));
    let heard = times.clone();
    let provider = Provider::new(move |request, stream| {
        let mut times = heard.lock().unwrap();
        times.insert(agent_of(request), Instant::now());
        let answer = if times.len() == 1 {
            response(429, "retry-after: 3\r\n", ANSWER)
        } else {
            response(200, "", ANSWER)
        };
        stream.write_all(answer.as_bytes()).unwrap();
        Then::Keep
    });
    let mut machines = Machines::start(1);
    let mut people = People::new(&mut machines, 1);
    put_both(&mut machines, &mut people, &provider, |it| program(it, ""));
    let mut agents = Vec::new();
    begin(&mut machines, &mut people, &mut agents, ONCE);
    assert_eq!(ends(&mut machines, &mut people, &agents), [ANSWER]);

    // This one waits for a shorter time than the provider wants.
    let soon = SystemTime::now() + Duration::from_secs(1);
    let soon = soon.duration_since(UNIX_EPOCH).unwrap().as_millis();
    let hasty = program(&address(&provider, ONCE), &format!(r#","deadline":{soon}"#));
    put_program(&mut machines, &mut people, "hasty", &hasty);
    for name in ["hasty", ONCE, ONCE, AGAIN] {
        begin(&mut machines, &mut people, &mut agents, name);
    }
    let ends = ends(&mut machines, &mut people, &agents);
    assert_eq!(ends[2..], [ANSWER; 3]);
    let times = times.lock().unwrap();
    let since = |agent: usize| times[&agents[agent]] - times[&agents[0]];
    assert!(since(2) >= PAUSE && since(3) >= PAUSE);
    // Another tool's calls have nothing to do with it.
    assert!(since(4) < PAUSE / 2);
    assert_eq!(ends[1], TIMED_OUT);
    assert!(!times.contains_key(&agents[1]));
}

/// A provider that answers nobody until it is told to.
fn patient_provider() -> (Provider, Arc<(Mutex<bool>, Condvar)>) {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let own = gate.clone();
    let provider = Provider::new(move |_, stream| {
        let (is_open, opened) = &*own;
        let is_closed = |is_open: &mut bool| !*is_open;
        drop(opened.wait_while(is_open.lock().unwrap(), is_closed));
        let _ = stream.write_all(response(200, "", ANSWER).as_bytes());
        Then::Keep
    });
    (provider, gate)
}

fn a_gateway_that_dies_loses_only_the_calls_that_it_had_room_for() {
    const ROOM: usize = 1_000;
    let (provider, gate) = patient_provider();
    let mut machines = Machines::start(1);
    let mut people = People::new(&mut machines, 1);
    put_both(&mut machines, &mut people, &provider, |it| program(it, ""));
    let mut agents = Vec::new();
    for _ in 0..1_600 {
        begin(&mut machines, &mut people, &mut agents, ONCE);
    }
    people.wait(&mut machines);
    let start = Instant::now();
    while provider.heard().len() < ROOM {
        assert!(start.elapsed() < PATIENCE);
        thread::sleep(Duration::from_millis(10));
    }
    // Time enough for more of them, if they could leave.
    thread::sleep(Duration::from_millis(500));
    assert_eq!(provider.heard().len(), ROOM);
    assert!(machines.kill_child(1, Child::Gateway));
    *gate.0.lock().unwrap() = true;
    gate.1.notify_all();

    let ends = ends(&mut machines, &mut people, &agents);
    let count = |what: &str| ends.iter().filter(|end| *end == what).count();
    let (unknown, failed) = (count(UNKNOWN), count(FAILED));
    println!("{unknown} unknown, {failed} failed");
    assert_eq!(unknown, ROOM);
    // Those that were claimed for the gateway when it had no more room.
    assert!(failed <= 256);
    assert_eq!(count(ANSWER), agents.len() - unknown - failed);
    assert!(asked(&provider).values().all(|times| *times == 1));
}

fn a_machine_that_lost_the_lead_sends_nothing_that_waited() {
    let provider = Provider::new(|request, stream| {
        let is_first = agent_of(request) == 100_001;
        let answer = if is_first {
            // It answers when it is asked again.
            response(429, "retry-after: 6\r\n", "")
        } else {
            response(200, "", ANSWER)
        };
        let _ = stream.write_all(answer.as_bytes());
        Then::Keep
    });
    let mut machines = Machines::start(3);
    let mut people = People::new(&mut machines, 1);
    put_both(&mut machines, &mut people, &provider, |it| program(it, ""));
    let mut agents = Vec::new();
    begin(&mut machines, &mut people, &mut agents, AGAIN);
    let start = Instant::now();
    while provider.heard().is_empty() {
        assert!(start.elapsed() < PATIENCE);
        thread::sleep(Duration::from_millis(1));
    }
    thread::sleep(Duration::from_millis(500));
    for _ in 0..5 {
        begin(&mut machines, &mut people, &mut agents, AGAIN);
    }
    people.wait(&mut machines);
    thread::sleep(Duration::from_millis(500));
    // Only the leader has a gateway. Alone it can't lead, and doesn't hear what the others do.
    let has_gateway = |id: &u16| machines.has_child(*id, Child::Gateway);
    let leader = machines.all().find(has_gateway).unwrap();
    let others: Vec<_> = machines.all().filter(|id| *id != leader).collect();
    for id in &others {
        machines.freeze(*id, true);
    }
    thread::sleep(Duration::from_secs(8));
    assert_eq!(provider.heard().len(), 1);
    for id in others {
        machines.freeze(id, false);
    }
    let later = agents.split_off(1);
    assert_eq!(ends(&mut machines, &mut people, &later), [ANSWER; 5]);
}

fn calls_wait_while_no_gateway_starts() {
    let provider = slow_provider();
    let mut machines = Machines::start(1);
    let mut people = People::new(&mut machines, 1);
    put_both(&mut machines, &mut people, &provider, |it| program(it, ""));
    machines.forbid_gateways();
    let mut agents = Vec::new();
    for name in [ONCE, AGAIN, ONCE, AGAIN] {
        begin(&mut machines, &mut people, &mut agents, name);
    }
    people.wait(&mut machines);
    thread::sleep(Duration::from_millis(1_500));
    machines.allow_gateways();
    assert_eq!(ends(&mut machines, &mut people, &agents), [ANSWER; 4]);
    assert!(asked(&provider).values().all(|times| *times == 1));
}

fn a_machine_waits_until_its_old_gateways_are_gone() {
    const WHILE: Duration = Duration::from_secs(1);
    let mut machines = Machines::start(1);
    machines.kill(1);
    let gateways = fs::File::open(machines.data(1).join("gateways")).unwrap();
    gateways.lock().unwrap();
    let start = Instant::now();
    thread::spawn(move || {
        thread::sleep(WHILE);
        drop(gateways);
    });
    machines.begin(1);
    assert!(start.elapsed() >= WHILE);
}
