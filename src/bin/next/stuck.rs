//! What goes on only when a person does something: `colossal stuck` shows it, and `answer`, `agree`,
//! `refuse` and `settle` do it.

use colossal_core::Held;
use colossal_door::view::{Done, Needs, Page, Stuck};
use colossal_door::{Dollars, Hash, form};
use ureq::http::Method;

use crate::agents::{dollars, more, most};
use crate::arguments::Arguments;
use crate::ask;
use crate::client::{Address, Change, Client};
use crate::failure::{Failure, Kind, Result, UNCHANGED};
use crate::paused::{self, Seen};
use crate::screen::{Screen, indent, line};
use crate::send::said;
use crate::shell::suggest;
use crate::time::away;

pub(crate) fn list(arguments: &Arguments, screen: Screen) -> Result<()> {
    let client = Client::open(arguments)?;
    let place = arguments.get("--in");
    let address = Address::new(["stuck"]).inside(place);
    let it: Page<Stuck> = client.list(&address, most(arguments)?)?;
    let paused = paused::find(&client, place)?;
    screen.show(&Seen { it, paused }, |Seen { it, paused }| {
        let paused = paused.iter().map(|it| paused::describe(arguments, it));
        let items = it.items.iter().map(|it| describe(arguments, it));
        let all: Vec<_> = paused.chain(items).collect();
        if all.is_empty() {
            return "Nothing waits for a person.".to_owned();
        }
        all.join("\n\n") + more(it.next.as_deref())
    });
    Ok(())
}

/// With the commands that help.
fn describe(arguments: &Arguments, stuck: &Stuck) -> String {
    let about = |command, name: &str| suggest(arguments, command, name, None);
    let commands = match &stuck.needs {
        Needs::Resume { .. } => {
            vec![suggest(
                arguments,
                "resume",
                &stuck.agent,
                Some(&stuck.place),
            )]
        }
        Needs::Answer { question, .. } => vec![about("answer", question).map(|it| it + " TEXT")],
        Needs::Decide { call, .. } => vec![about("agree", call), about("refuse", call)],
        Needs::Settle { call, .. } => {
            let settle = about("settle", call);
            let found = [
                "--happened no",
                "--happened yes --cost DOLLARS --answer TEXT",
            ];
            let commands = found.map(|found| settle.as_ref().map(|it| format!("{it} {found}")));
            commands.to_vec()
        }
    };
    let commands = commands.into_iter().flatten().map(|it| format!("\n  {it}"));
    words(stuck) + &commands.collect::<String>()
}

/// Who waits for what.
pub(crate) fn words(stuck: &Stuck) -> String {
    let who = who(stuck);
    match &stuck.needs {
        Needs::Resume { held } => format!("{who} {}.", why_held(*held)),
        Needs::Answer { text, until, .. } => {
            let (text, until) = (indent(&text.to_text()), away(*until));
            format!("{who} asks, and gives up {until}:\n{text}")
        }
        Needs::Decide { .. } => request(stuck),
        Needs::Settle {
            tool,
            address,
            most,
            since,
            ..
        } => {
            let (since, most) = (away(*since), dollars(*most));
            let (tool, address) = (line(tool), indent(address));
            format!(
                "{who} called {tool} {since}, and nobody knows whether it happened. It cost {most} at \
                 most:\n{address}"
            )
        }
    }
}

fn who(stuck: &Stuck) -> String {
    let agent = line(&stuck.agent);
    match &*stuck.place {
        "" => agent,
        place => format!("{agent} in {}", line(place)),
    }
}

fn why_held(held: Held) -> &'static str {
    match held {
        Held::ByPerson => "is held by a person",
        Held::FailedTurns => "is held, since several turns in a row failed",
        Held::Crashed => "is held, since a step ended its worker twice",
        Held::Diverged => "is held, since its turn asked for something else when it ran again",
        Held::NotLoaded => "is held, since its program doesn't load on this release of Colossal",
    }
}

/// All of a call that someone has to agree to.
fn request(stuck: &Stuck) -> String {
    let Needs::Decide {
        tool,
        method,
        address,
        headers,
        body,
        most,
        until,
        ..
    } = &stuck.needs
    else {
        return String::new();
    };
    let (who, tool) = (who(stuck), line(tool));
    let (most, until) = (dollars(*most), away(*until));
    let method = method.as_deref().unwrap_or("(no method)");
    let mut lines = vec![format!("{method} {address}")];
    lines.extend(
        headers
            .iter()
            .map(|(name, value)| format!("{name}: {value}")),
    );
    lines.push(body.clone());
    let lines = indent(&lines.join("\n"));
    format!("{who} wants to call {tool} for {most} at most, and gives up {until}:\n{lines}")
}

pub(crate) fn answer(arguments: &Arguments, screen: Screen) -> Result<()> {
    let text = said(arguments.value("TEXT"))?;
    let address = Address::new(["questions", arguments.value("QUESTION")]);
    let reply = form::Reply { text };
    act(
        arguments,
        screen,
        &Change::with(Method::POST, address, &reply),
        "It has your answer.",
    )
}

pub(crate) fn agree(arguments: &Arguments, screen: Screen) -> Result<()> {
    let call = arguments.value("CALL");
    let request = match arguments.get("--request") {
        // Whoever knows the hash has seen it.
        Some(hash) => {
            let wrong =
                |error| Failure::typing(format!("--request: {error}"), "`stuck --json` has it.");
            Hash::try_from(hash.to_owned()).map_err(wrong)?
        }
        None if !ask::is_someone_there() => {
            let next =
                "Add `--request HASH`, with what `colossal stuck --json` says for this call.";
            return Err(Failure::typing("nobody is there to look at the call", next));
        }
        None => {
            let (seen, hash) = find(arguments, call)?;
            ask::confirm(arguments, &format!("{seen}\nMay it go out?"))?;
            hash
        }
    };
    let address = Address::new(["calls", call, "agree"]);
    let seconds = 3_600;
    let yes = form::Yes { request, seconds };
    act(
        arguments,
        screen,
        &Change::with(Method::POST, address, &yes),
        "It may go out within an hour.",
    )
}

pub(crate) fn refuse(arguments: &Arguments, screen: Screen) -> Result<()> {
    let call = arguments.value("CALL");
    let (_, request) = find(arguments, call)?;
    let address = Address::new(["calls", call, "refuse"]);
    let no = Change::with(Method::POST, address, &form::No { request });
    act(
        arguments,
        screen,
        &no,
        "It won't go out, and the agent hears that a person said no.",
    )
}

/// The request of a call that waits for someone to agree, and its hash.
fn find(arguments: &Arguments, call: &str) -> Result<(String, Hash)> {
    let stuck: Stuck = Client::open(arguments)?.get(&Address::new(["calls", call]))?;
    match &stuck.needs {
        Needs::Decide { request: hash, .. } => Ok((request(&stuck), *hash)),
        Needs::Settle { .. } | Needs::Resume { .. } | Needs::Answer { .. } => {
            let next = "Nobody knows whether it happened. `colossal settle` is for that.";
            Err(Failure::new(
                Kind::Refused,
                "this call went out already",
                next,
            ))
        }
    }
}

pub(crate) fn settle(arguments: &Arguments, screen: Screen) -> Result<()> {
    let cost = arguments
        .get("--cost")
        .map(str::parse::<Dollars>)
        .transpose();
    let cost = cost.map_err(|error| Failure::typing(format!("--cost: {error}"), UNCHANGED))?;
    let answer = arguments.get("--answer").map(str::to_owned);
    let (happened, cost) = match (arguments.get("--happened"), cost) {
        (Some("no"), cost) => (false, cost.unwrap_or_default()),
        (Some("yes"), Some(cost)) => (true, cost),
        (Some("yes"), None) => {
            let next = "Look it up at the provider, and add `--cost DOLLARS`.";
            return Err(Failure::typing(
                "if it happened, it may have cost something",
                next,
            ));
        }
        _ => {
            let next = "Look it up at the provider, and add `--happened yes` or `--happened no`.";
            return Err(Failure::typing(
                "someone has to say whether it happened",
                next,
            ));
        }
    };
    let address = Address::new(["calls", arguments.value("CALL")]);
    let finding = form::Finding {
        happened,
        answer,
        cost,
    };
    let change = Change::with(Method::POST, address, &finding);
    act(
        arguments,
        screen,
        &change,
        "It is settled, and the agent goes on.",
    )
}

/// Makes a change that needs nothing but to be made.
pub(crate) fn act(
    arguments: &Arguments,
    screen: Screen,
    change: &Change,
    words: &str,
) -> Result<()> {
    let done: Done = Client::open(arguments)?.make(change)?;
    screen.show(&done, |_| words.to_owned());
    Ok(())
}
