//! Stops agents and lets them go on: `colossal hold`, `resume` and `end`. Without an agent, `resume` is
//! about all that is in a paused boundary.

use colossal_door::view::Detail;
use ureq::http::Method;

use crate::arguments::Arguments;
use crate::ask;
use crate::client::{Address, Change, Client};
use crate::failure::Result;
use crate::screen::{Screen, line};
use crate::stuck::act;

pub(crate) fn hold(arguments: &Arguments, screen: Screen) -> Result<()> {
    let words = "It takes no more steps, and its messages wait. `colossal resume` lets it go on.";
    act(arguments, screen, &change(arguments, "hold"), words)
}

pub(crate) fn resume(arguments: &Arguments, screen: Screen) -> Result<()> {
    if arguments.get("AGENT").is_some() {
        let change = change(arguments, "resume");
        return act(arguments, screen, &change, "It goes on.");
    }
    let place = arguments.get("--in");
    let here = place.map_or_else(|| "here".to_owned(), |place| format!("in {}", line(place)));
    let question = format!("Everything {here} goes on, and the calls that waited go out. Go on?");
    ask::confirm(arguments, &question)?;
    let address = Address::new(["boundary", "resume"]).inside(place);
    let change = Change::new(Method::POST, address);
    act(arguments, screen, &change, "It goes on.")
}

fn change(arguments: &Arguments, what: &str) -> Change {
    let address = Address::new(["agents", arguments.value("AGENT"), what]);
    Change::new(Method::POST, address.inside(arguments.get("--in")))
}

pub(crate) fn end(arguments: &Arguments, screen: Screen) -> Result<()> {
    let name = arguments.value("AGENT");
    let address = Address::new(["agents", name]).inside(arguments.get("--in"));
    let Detail { agent, .. } = Client::open(arguments)?.get(&address)?;
    let helpers = match agent.agents {
        0 => String::new(),
        1 => " with its helper".to_owned(),
        count => format!(" with its {count} helpers"),
    };
    let name = line(name);
    let question = format!("{name} ends{helpers}, and nobody can bring back what it keeps. Go on?");
    ask::confirm(arguments, &question)?;
    act(
        arguments,
        screen,
        &Change::new(Method::DELETE, address),
        "It has ended.",
    )
}
