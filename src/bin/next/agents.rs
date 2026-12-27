//! Looks at agents: `colossal agents`, `colossal agent NAME` and `colossal why NAME`.

use colossal_door::view::{
    Agent, AgentState, CallStage, Detail, On, Page, Spent, Turn, TurnState, Wait, Why,
};
use colossal_door::{Dollars, Limits};
use serde::Serialize;

use crate::arguments::Arguments;
use crate::client::{Address, Client};
use crate::failure::{Failure, Result};
use crate::screen::{Cell, Colour, Screen, bytes};
use crate::time::away;

/// What a list shows if nobody asks for more.
const MOST: usize = 100;

pub(crate) fn list(arguments: &Arguments, screen: Screen) -> Result<()> {
    let client = Client::open(arguments)?;
    let address = Address::new(["agents"]).inside(arguments.get("--in"));
    let agents: Page<Agent> = client.list(&address, most(arguments)?)?;
    screen.show(&agents, |Page { items, next }| {
        if items.is_empty() {
            return "There are no agents here. `colossal send NAME TEXT --program PROGRAM` makes one."
                .to_owned();
        }
        let rows: Vec<_> = items.iter().map(row).collect();
        let names = ["NAME", "STATE", "PROGRAM", "TURNS", "INBOX", "KEEPS", "TODAY"];
        screen.table(names, &rows) + more(next.as_deref())
    });
    Ok(())
}

/// How many items of a list someone wants to see.
pub(crate) fn most(arguments: &Arguments) -> Result<usize> {
    let wrong = |_| Failure::typing("--most takes a number", "Without it, 100 are shown.");
    let most = arguments.get("--most");
    most.map_or(Ok(MOST), |most| most.parse().map_err(wrong))
}

pub(crate) fn more(next: Option<&str>) -> &'static str {
    match next {
        None => "",
        Some(_) => "\n\nThere are more. `--most 1000` shows up to a thousand.",
    }
}

fn row(agent: &Agent) -> [Cell; 7] {
    [
        agent.name.as_str().into(),
        state(agent.state),
        agent.program.as_str().into(),
        agent.turn.to_string().into(),
        agent.inbox.to_string().into(),
        bytes(agent.bytes).into(),
        dollars(agent.spent.day).into(),
    ]
}

fn state(state: AgentState) -> Cell {
    match state {
        AgentState::Idle => "idle".into(),
        AgentState::Running => Cell::new("running", Colour::Green),
        AgentState::Waiting => Cell::new("waiting", Colour::Yellow),
        AgentState::Held => Cell::new("held", Colour::Red),
        AgentState::Stopped => Cell::new("stopped", Colour::Red),
        AgentState::Ended => "ended".into(),
    }
}

/// One agent, with its last turns.
#[derive(Serialize)]
struct Whole {
    #[serde(flatten)]
    detail: Detail,
    turns: Vec<Turn>,
}

pub(crate) fn one(arguments: &Arguments, screen: Screen) -> Result<()> {
    let client = Client::open(arguments)?;
    let (name, place) = (arguments.value("AGENT"), arguments.get("--in"));
    let detail = client.get(&Address::new(["agents", name]).inside(place))?;
    let turns: Page<Turn> = client.get(&Address::new(["agents", name, "turns"]).inside(place))?;
    let turns = turns.items;
    screen.show(&Whole { detail, turns }, |Whole { detail, turns }| {
        let detail = describe(detail, screen);
        if turns.is_empty() {
            return detail;
        }
        let rows: Vec<_> = turns.iter().map(turn).collect();
        let turns = screen.table(["TURN", "STATE", "WHAT CAME OF IT"], &rows);
        format!("{detail}\n\n{turns}")
    });
    Ok(())
}

fn describe(Detail { agent, waits }: &Detail, screen: Screen) -> String {
    let Agent { spent, limits, .. } = agent;
    let mut rows: Vec<[Cell; 2]> = vec![
        ["state".into(), state(agent.state)],
        ["program".into(), agent.program.as_str().into()],
        ["messages that wait".into(), agent.inbox.to_string().into()],
        ["helpers".into(), agent.agents.to_string().into()],
        ["keeps".into(), bytes(agent.bytes).into()],
        ["spent".into(), spending(spent).into()],
        ["limits".into(), limits_in_words(limits).into()],
    ];
    rows.extend(waits.iter().map(|it| ["waits for".into(), wait(it).into()]));
    screen.table(["AGENT", &agent.name], &rows)
}

fn spending(spent: &Spent) -> String {
    let Spent {
        day,
        month,
        all,
        set_aside,
    } = *spent;
    let [day, month, all, set_aside] = [day, month, all, set_aside].map(dollars);
    format!(
        "{day} today, {month} this month, {all} in all, and {set_aside} set aside for open calls"
    )
}

pub(crate) fn dollars(amount: Dollars) -> String {
    format!("${amount}")
}

pub(crate) fn limits_in_words(limits: &Limits) -> String {
    let Limits {
        day,
        month,
        all,
        agents,
        bytes: kept,
        steps,
    } = limits;
    let parts = [
        day.map(|day| format!("{} a day", dollars(day))),
        month.map(|month| format!("{} a month", dollars(month))),
        all.map(|all| format!("{} in all", dollars(all))),
        agents.map(|agents| format!("{agents} agents")),
        kept.map(|kept| format!("{} kept", bytes(kept))),
        steps.map(|steps| format!("{steps} steps a second")),
    ];
    let parts: Vec<_> = parts.into_iter().flatten().collect();
    if parts.is_empty() {
        "none of its own".to_owned()
    } else {
        parts.join(", ")
    }
}

fn turn(turn: &Turn) -> [Cell; 3] {
    let (state, what) = match &turn.state {
        TurnState::Open { steps, .. } => (
            Cell::new("open", Colour::Yellow),
            format!("{steps} steps so far"),
        ),
        TurnState::Failed(failed) => (Cell::new("failed", Colour::Red), failed.reason.clone()),
        TurnState::Done { reply } => ("done".into(), reply.to_text()),
    };
    let what: String = what.chars().take(100).collect();
    [turn.turn.to_string().into(), state, what.into()]
}

fn wait(wait: &Wait) -> String {
    let what = match &wait.on {
        On::Call { tool, address, .. } => format!("{tool} at {address}"),
        On::Answer { text, .. } => format!("an answer to {:?}", text.to_text()),
        On::Message => "its next message".to_owned(),
        On::Timer => return format!("the time, {}", away(wait.until)),
    };
    format!("{what}, and gives up {}", away(wait.until))
}

pub(crate) fn why(arguments: &Arguments, screen: Screen) -> Result<()> {
    let client = Client::open(arguments)?;
    let name = arguments.value("AGENT");
    let address = Address::new(["agents", name, "why"]).inside(arguments.get("--in"));
    let why: Why = client.get(&address)?;
    screen.show(&why, |why| {
        let mut lines = why.because.clone();
        if let Some(Turn {
            turn,
            state: TurnState::Failed(failed),
        }) = &why.last_failed
        {
            lines.push(format!("Its turn {turn} failed: {}", failed.reason));
        }
        if why.detail.agent.held.is_some() {
            lines.push(format!("  colossal resume {name}"));
        }
        lines.extend(why.detail.waits.iter().filter_map(what_to_do));
        lines.join("\n")
    });
    Ok(())
}

/// If a wait is for a person, what they can type.
fn what_to_do(wait: &Wait) -> Option<String> {
    match &wait.on {
        On::Answer { question, text, .. } => {
            let text = text.to_text();
            Some(format!("{text}\n  colossal answer {question} TEXT"))
        }
        On::Call { call, stage, .. } => match stage {
            CallStage::Asking => Some(format!("  colossal agree {call}")),
            CallStage::Unknown => Some(format!("  colossal settle {call}")),
            CallStage::Paused | CallStage::Ready | CallStage::Sent => None,
        },
        On::Message | On::Timer => None,
    }
}
