//! Calls to a provider that the test plays, from agents on machines whose gateways die too.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{fs, thread};

use colossal_core::testing::Dice;
use colossal_core::{BoundaryId, Command, Money, Price, Tool, ToolKey};
use colossal_gateway::testing::{Provider, Then, response};

use super::agents::{put_program, with_javascript};
use super::agreement::STILL;
use super::faults::{Faults, setting};
use super::machines::{Child, Machines, PATIENCE};
use super::people::People;
use super::provider::{
    AGAIN, ANSWER, FAILED, ONCE, OTHER, REFUSED, TIMED_OUT, UNKNOWN, address, agent_of, asked,
    begin, ends, in_javascript, let_through, money, patient_provider, program, put_all, put_tool,
    slow_provider, tool, wait_until_heard, writes_down,
};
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
        "a_call_that_nobody_waits_for_gives_its_money_back",
        Needs::Nothing,
        a_call_that_nobody_waits_for_gives_its_money_back,
    ),
    (
        "calls_go_out_without_a_pause",
        Needs::Nothing,
        calls_go_out_without_a_pause,
    ),
    (
        "calls_that_can_never_go_out_are_refused",
        Needs::Nothing,
        calls_that_can_never_go_out_are_refused,
    ),
    (
        "a_call_costs_what_the_price_list_says",
        Needs::Nothing,
        a_call_costs_what_the_price_list_says,
    ),
    (
        "a_busy_tool_keeps_no_other_waiting",
        Needs::Threads,
        a_busy_tool_keeps_no_other_waiting,
    ),
    (
        "a_gateway_that_dies_loses_only_the_calls_that_it_had_room_for",
        Needs::Threads,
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

fn call_while_all_goes_wrong(machines: &mut Machines, program: impl Fn(&str) -> String) {
    let provider = slow_provider();
    let mut people = People::new(machines, setting("COLOSSAL_SEED", 1));
    put_all(machines, &mut people, &provider, program);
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
    let money = money(machines, &agents);
    let asked = asked(&provider);
    let mut counts: BTreeMap<_, usize> = BTreeMap::new();
    for (index, (agent, end)) in agents.iter().zip(&ends).enumerate() {
        let name = [ONCE, AGAIN][index % 2];
        *counts.entry((name, &**end)).or_default() += 1;
        let times = asked
            .get(agent)
            .map_or(0, |times| u64::try_from(*times).unwrap());
        let (Money(spent), Money(held)) = money[index];
        let is_right = match (name, &**end) {
            // Whatever the provider heard is paid.
            (AGAIN, ANSWER) => times >= 1 && spent >= times && held == 0,
            (ONCE, ANSWER) => times == 1 && spent == 1 && held == 0,
            (ONCE, FAILED | TIMED_OUT) => times == 0 && spent == 0 && held == 0,
            // It stays set aside, since a person may find out.
            (ONCE, UNKNOWN) => times <= 1 && spent == 0 && held == 1,
            _ => false,
        };
        assert!(
            is_right,
            "{name} {agent} went out {times} times: {end}, {:?}",
            money[index]
        );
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

/// Turns the first call to each tool but the last away, for so many seconds, and answers the others.
/// Says when it was first asked for each agent's message.
fn strict_provider(pause: u64) -> (Provider, Arc<Mutex<BTreeMap<u64, Instant>>>) {
    let times = Arc::new(Mutex::new(BTreeMap::new()));
    let own = times.clone();
    let turned_away = Mutex::new(BTreeSet::from([OTHER.to_owned()]));
    let provider = Provider::new(move |request, stream| {
        let mut times = own.lock().unwrap();
        times.entry(agent_of(request)).or_insert_with(Instant::now);
        let tool = request.split('/').nth(1).unwrap().to_owned();
        let answer = if turned_away.lock().unwrap().insert(tool) {
            response(429, &format!("retry-after: {pause}\r\n"), ANSWER)
        } else {
            response(200, "", ANSWER)
        };
        let _ = stream.write_all(answer.as_bytes());
        Then::Keep
    });
    (provider, times)
}

/// Waits until the provider has heard so many requests, and long enough for more of them, if they
/// could leave.
fn wait_for_all(provider: &Provider, count: usize) {
    wait_until_heard(provider, count);
    thread::sleep(Duration::from_millis(500));
}

fn a_provider_that_wants_a_pause_gets_it() {
    const PAUSE: Duration = Duration::from_secs(4);
    let (provider, times) = strict_provider(PAUSE.as_secs());
    let mut machines = Machines::start(1);
    let mut people = People::new(&mut machines, 1);
    put_all(&mut machines, &mut people, &provider, |it| program(it, ""));
    let mut agents = Vec::new();
    for name in [ONCE, AGAIN] {
        begin(&mut machines, &mut people, &mut agents, name);
    }
    people.wait(&mut machines);
    wait_for_all(&provider, 2);

    // These wait for a shorter time than the provider wants.
    let soon = SystemTime::now() + Duration::from_secs(1);
    let soon = soon.duration_since(UNIX_EPOCH).unwrap().as_millis();
    let hasty = [("hasty", ONCE), ("hastier", AGAIN)];
    for (name, tool) in hasty {
        let deadline = format!(r#","deadline":{soon}"#);
        let text = program(&address(&provider, tool), &deadline);
        put_program(&mut machines, &mut people, name, &text);
    }
    for name in ["hasty", "hastier", ONCE, AGAIN, OTHER] {
        begin(&mut machines, &mut people, &mut agents, name);
    }
    let ends = ends(&mut machines, &mut people, &agents);
    assert_eq!(ends[..4], [ANSWER, ANSWER, TIMED_OUT, TIMED_OUT]);
    assert_eq!(ends[4..], [ANSWER; 3]);
    let times = times.lock().unwrap();
    let time = |agent: usize| times.get(&agents[agent]).copied();
    assert_eq!((time(2), time(3)), (None, None));
    assert!(time(4) >= time(0).map(|it| it + PAUSE));
    assert!(time(5) >= time(1).map(|it| it + PAUSE));
    // Another tool's calls have nothing to do with it.
    assert!(time(6) < time(0).map(|it| it + PAUSE));
}

fn a_call_that_nobody_waits_for_gives_its_money_back() {
    let (provider, _) = strict_provider(600);
    let mut machines = Machines::start(1);
    let mut people = People::new(&mut machines, 1);
    let soon = SystemTime::now() + Duration::from_secs(3);
    let soon = soon.duration_since(UNIX_EPOCH).unwrap().as_millis();
    let deadline = format!(r#","deadline":{soon}"#);
    put_all(&mut machines, &mut people, &provider, |it| {
        program(it, &deadline)
    });
    let mut agents = Vec::new();
    begin(&mut machines, &mut people, &mut agents, AGAIN);
    people.wait(&mut machines);
    wait_for_all(&provider, 1);
    begin(&mut machines, &mut people, &mut agents, AGAIN);
    let ends = ends(&mut machines, &mut people, &agents);
    assert_eq!(ends, [TIMED_OUT; 2]);
    // It is given back long before the provider wants to be asked again.
    let start = Instant::now();
    while money(&mut machines, &agents)[1] != (Money::ZERO, Money::ZERO) {
        assert!(start.elapsed() < PATIENCE);
        thread::sleep(Duration::from_millis(50));
    }
}

fn calls_go_out_without_a_pause() {
    let provider = Provider::new(|_, stream| {
        let _ = stream.write_all(response(200, "", ANSWER).as_bytes());
        Then::Keep
    });
    let mut machines = Machines::start(1);
    let mut people = People::new(&mut machines, 1);
    put_all(&mut machines, &mut people, &provider, |it| program(it, ""));
    let mut agents = Vec::new();
    let mut dice = Dice(1);
    let first = Instant::now();
    let mut quarters = [0; 4];
    for _ in 0..100 {
        thread::sleep(Duration::from_millis(dice.roll(100)));
        begin(&mut machines, &mut people, &mut agents, ONCE);
        let begun = Instant::now();
        while provider.heard().len() < agents.len() {
            let call = agents.len();
            assert!(begun.elapsed() < PATIENCE, "call {call} doesn't go out");
            people.go_on(&mut machines, Duration::from_millis(1));
        }
        let quarter = first.elapsed().as_millis() % 100 / 25;
        quarters[usize::try_from(quarter).unwrap()] += 1;
    }
    // Calls that waited for a tick, which comes every 100 ms, would all leave right after one. How
    // long each takes says less, since that depends on what else the computer does.
    assert!(quarters.iter().all(|calls| *calls >= 5), "{quarters:?}");
}

fn calls_that_can_never_go_out_are_refused() {
    let (provider, _) = strict_provider(60);
    let mut machines = Machines::start(1);
    let mut people = People::new(&mut machines, 1);
    put_all(&mut machines, &mut people, &provider, |it| program(it, ""));
    let key = ToolKey {
        name: "key".into(),
        header: "authorization".into(),
    };
    let with_key = Tool {
        key: Some(key),
        ..tool(&provider, OTHER)
    };
    put_tool(&mut machines, &mut people, OTHER, with_key);
    let mut agents = Vec::new();
    begin(&mut machines, &mut people, &mut agents, ONCE);
    people.wait(&mut machines);
    wait_for_all(&provider, 1);
    for name in [ONCE, OTHER] {
        begin(&mut machines, &mut people, &mut agents, name);
    }
    people.wait(&mut machines);
    thread::sleep(Duration::from_millis(500));
    // The second call waits. Its tool goes, and with the machine all that it knew of the pause.
    let command = Command::RemoveTool {
        boundary: BoundaryId::OUTERMOST,
        name: ONCE.into(),
    };
    people.ask(&mut machines, command);
    people.wait(&mut machines);
    machines.kill(1);
    machines.begin(1);
    let ends = ends(&mut machines, &mut people, &agents);
    assert_eq!(ends, [ANSWER, REFUSED, REFUSED]);
    assert_eq!(provider.heard().len(), 1);
}

fn a_call_costs_what_the_price_list_says() {
    const COST: Money = Money(10 * 4_000 + 5 * 20_000);
    let provider = Provider::new(|_, stream| {
        // The spaces are what the agent writes down.
        let answer = r#"{"usage":{"input_tokens":10,"output_tokens":5}}      "#;
        let _ = stream.write_all(response(200, "", answer).as_bytes());
        Then::Keep
    });
    let mut machines = Machines::start(1);
    let mut people = People::new(&mut machines, 1);
    let by_list = Tool {
        price: Price::List {
            name: "shipped".into(),
            worst: Money(1_000_000_000),
        },
        address: format!("http://{}/v1", provider.address).parse().unwrap(),
        ..tool(&provider, ONCE)
    };
    put_tool(&mut machines, &mut people, "model", by_list);
    let body = r#"{\"model\":\"claude-opus-5-6\",\"max_tokens\":100,\"messages\":[]}"#;
    let call = format!(
        r#"{{"call":{{"tag":1,"method":"POST","url":"http://{}/v1/messages","headers":[],"body":"{body}"}}}}"#,
        provider.address
    );
    put_program(&mut machines, &mut people, "model", &writes_down(&call));
    let mut agents = Vec::new();
    begin(&mut machines, &mut people, &mut agents, "model");
    ends(&mut machines, &mut people, &agents);
    assert_eq!(money(&mut machines, &agents), [(COST, Money::ZERO)]);
}

fn a_busy_tool_keeps_no_other_waiting() {
    const ROOM: usize = 1_000;
    let (provider, gate) = patient_provider();
    let mut machines = Machines::start(1);
    let mut people = People::new(&mut machines, 1);
    put_all(&mut machines, &mut people, &provider, |it| program(it, ""));
    let mut agents = Vec::new();
    for _ in 0..ROOM + 300 {
        begin(&mut machines, &mut people, &mut agents, AGAIN);
    }
    people.wait(&mut machines);
    wait_for_all(&provider, ROOM);
    begin(&mut machines, &mut people, &mut agents, OTHER);
    people.wait(&mut machines);
    thread::sleep(Duration::from_millis(500));
    // The call may go out only once, so it has to be claimed before it leaves. The others take what is
    // free while its claim is on the way, and on a slow machine that is more than one round. 100 is far
    // less than the 300 that wait, so a gateway that served them in order would not get there.
    let is_other_heard = || {
        let heard = provider.heard();
        heard.iter().any(|(_, request)| request.contains(OTHER))
    };
    let mut heard = ROOM;
    while !is_other_heard() {
        assert!(
            heard < ROOM + 100,
            "the other tool still waits after 100 calls"
        );
        heard += 10;
        let_through(&gate, 10);
        wait_for_all(&provider, heard);
        assert_eq!(provider.heard().len(), heard);
    }
    let_through(&gate, usize::MAX);
    let ends = ends(&mut machines, &mut people, &agents);
    assert!(ends.iter().all(|end| end == ANSWER));
}

fn a_gateway_that_dies_loses_only_the_calls_that_it_had_room_for() {
    const ROOM: usize = 1_000;
    const MORE: usize = 70;
    let (provider, gate) = patient_provider();
    let mut machines = Machines::start(1);
    let mut people = People::new(&mut machines, 1);
    put_all(&mut machines, &mut people, &provider, |it| program(it, ""));
    let mut agents = Vec::new();
    // If more than 128 come at once, macOS cuts some off after they said what they want, and
    // nobody knows what became of those either.
    for end in (50..ROOM).step_by(50).chain([ROOM + MORE]) {
        while agents.len() < end {
            begin(&mut machines, &mut people, &mut agents, ONCE);
        }
        people.wait(&mut machines);
        wait_until_heard(&provider, end.min(ROOM));
    }
    wait_for_all(&provider, ROOM);
    assert_eq!(provider.heard().len(), ROOM);
    assert!(machines.kill_child(1, Child::Gateway));
    // On macOS its threads go on for a moment, so an answer that comes now may still get through.
    thread::sleep(Duration::from_millis(500));
    let_through(&gate, usize::MAX);

    let ends = ends(&mut machines, &mut people, &agents);
    let count = |what: &str| ends.iter().filter(|end| *end == what).count();
    let (unknown, failed) = (count(UNKNOWN), count(FAILED));
    println!("{unknown} unknown, {failed} failed");
    assert_eq!(unknown, ROOM);
    // Those that were claimed for the gateway when it had no more room.
    assert!(failed <= MORE);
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
    put_all(&mut machines, &mut people, &provider, |it| program(it, ""));
    let mut agents = Vec::new();
    begin(&mut machines, &mut people, &mut agents, AGAIN);
    people.wait(&mut machines);
    wait_for_all(&provider, 1);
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
    put_all(&mut machines, &mut people, &provider, |it| program(it, ""));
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
