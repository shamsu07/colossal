//! A provider that a test plays, and agents that make calls to it.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use colossal_core::{BoundaryId, Command, Millis, Money, Price, Sending, Tool};
use colossal_gateway::testing::{Provider, Then, response};

use super::agents::{heard, name, put_program, send};
use super::machines::{Machines, PATIENCE};
use super::people::{People, ask_one};
use super::wire::{Outcome, Wish};

/// The tools, which are also the last part of their addresses and the programs that use them. With
/// the first a call goes out at most once, and with the second until there is an answer.
pub(crate) const ONCE: &str = "once";
pub(crate) const AGAIN: &str = "again";
/// Like the first, but another tool.
pub(crate) const OTHER: &str = "other";
/// What the provider says, and how calls end that it didn't answer, in as many characters.
pub(crate) const ANSWER: &str = "answer";
pub(crate) const FAILED: &str = "failed";
pub(crate) const UNKNOWN: &str = "nknown";
pub(crate) const TIMED_OUT: &str = "medOut";
pub(crate) const REFUSED: &str = "efused";

/// Asks the tool at `address` for its message, and writes down both that and how the call ended.
pub(crate) fn program(address: &str, terms: &str) -> String {
    writes_down(&format!(
        r#"{{"call":{{"tag":1,"method":"GET","url":"{address}/$$$$$$","headers":[]{terms}}}}}"#
    ))
}

/// Makes this call, and writes down the message and how the call ended.
pub(crate) fn writes_down(call: &str) -> String {
    let list = r#"{"append":{"name":"heard","items":["$$$$$$%%%%%%"]}}"#;
    format!(
        r#"*{{"status":"open","effects":[{call}]}}
{{"status":"done","effects":[{list}]}}"#
    )
}

pub(crate) fn in_javascript(address: &str) -> String {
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

pub(crate) fn address(provider: &Provider, tool: &str) -> String {
    format!("http://{}/{tool}", provider.address)
}

pub(crate) fn tool(provider: &Provider, name: &str) -> Tool {
    let (sending, patience) = if name == AGAIN {
        (Sending::Repeat, Millis(3_600_000))
    } else {
        // An agent hears only then that nobody knows what became of its call.
        (Sending::Once, Millis(20_000))
    };
    Tool {
        address: address(provider, name).parse().unwrap(),
        key: None,
        sending,
        price: Price::Fixed(Money(1)),
        room: 1_000,
        patience,
        ask_first: false,
    }
}

pub(crate) fn put_tool(machines: &mut Machines, people: &mut People, name: &str, tool: Tool) {
    let command = Command::PutTool {
        boundary: BoundaryId::OUTERMOST,
        name: name.into(),
        tool,
    };
    people.ask(machines, command);
    people.wait(machines);
}

/// Puts all tools and a program for each.
pub(crate) fn put_all(
    machines: &mut Machines,
    people: &mut People,
    provider: &Provider,
    program: impl Fn(&str) -> String,
) {
    for name in [ONCE, AGAIN, OTHER] {
        put_tool(machines, people, name, tool(provider, name));
        put_program(machines, people, name, &program(&address(provider, name)));
    }
}

/// Has a new agent run this program, which makes one call. Its message is its own number, which has
/// six digits.
pub(crate) fn begin(
    machines: &mut Machines,
    people: &mut People,
    agents: &mut Vec<u64>,
    program: &str,
) {
    let agent = 100_001 + u64::try_from(agents.len()).unwrap();
    assert!(agent < 1_000_000);
    agents.push(agent);
    send(machines, people, (agent, program), &agent.to_string());
}

/// How each agent's call ended, as each machine says.
pub(crate) fn ends(machines: &mut Machines, people: &mut People, agents: &[u64]) -> Vec<String> {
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

/// What each agent has spent, and what is set aside for it.
pub(crate) fn money(machines: &mut Machines, agents: &[u64]) -> Vec<(Money, Money)> {
    let parts = agents.chunks(1_000).flat_map(|agents| {
        let names = agents.iter().map(|agent| name(*agent));
        let money = ask_one(machines, 1, || Wish::ReadMoney(names.clone().collect()));
        let Outcome::Money(money) = money else {
            panic!("{money:?}");
        };
        money
    });
    parts.collect()
}

/// How often the provider was asked for each agent's message.
pub(crate) fn asked(provider: &Provider) -> BTreeMap<u64, usize> {
    let mut asked = BTreeMap::new();
    for (_, request) in provider.heard() {
        *asked.entry(agent_of(&request)).or_default() += 1;
    }
    asked
}

pub(crate) fn agent_of(request: &str) -> u64 {
    let path = request.split(' ').nth(1).unwrap();
    path.rsplit('/').next().unwrap().parse().unwrap()
}

/// One that takes a moment to answer.
pub(crate) fn slow_provider() -> Provider {
    Provider::new(|request, stream| {
        thread::sleep(Duration::from_millis(agent_of(request) % 40));
        // The gateway may be gone.
        let _ = stream.write_all(response(200, "", ANSWER).as_bytes());
        Then::Keep
    })
}

pub(crate) fn wait_until_heard(provider: &Provider, count: usize) {
    let start = Instant::now();
    while provider.heard().len() < count {
        assert!(start.elapsed() < PATIENCE);
        thread::sleep(Duration::from_millis(10));
    }
}

/// How many more requests a provider answers.
pub(crate) type Gate = Arc<(Mutex<usize>, Condvar)>;

pub(crate) fn let_through(gate: &Gate, count: usize) {
    let (left, opened) = &**gate;
    *left.lock().unwrap() = count;
    opened.notify_all();
}

/// A provider that answers nobody until its gate lets them through.
pub(crate) fn patient_provider() -> (Provider, Gate) {
    let gate = Gate::default();
    let own = gate.clone();
    let provider = Provider::new(move |_, stream| {
        let (left, opened) = &*own;
        let mut left = opened
            .wait_while(left.lock().unwrap(), |left| *left == 0)
            .unwrap();
        *left -= 1;
        drop(left);
        let _ = stream.write_all(response(200, "", ANSWER).as_bytes());
        Then::Keep
    });
    (provider, gate)
}
