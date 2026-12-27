//! `colossal apply FILE` makes a boundary what a file says: limits, tools and their keys, programs,
//! people, and the boundaries inside. It adds and changes, and never deletes what the file leaves out.
//!
//! Whoever applies a file again changes only what isn't there yet, so a file that failed in the middle
//! can be applied again. A program is the exception: nobody can see that its text is the same.

use std::collections::BTreeMap;
use std::env;
use std::path::Path;

use colossal_door::form;
use serde::{Deserialize, Serialize};
use ureq::http::Method;

use crate::arguments::Arguments;
use crate::ask;
use crate::client::{Change, Client};
use crate::failure::{Failure, Result, UNCHANGED};
use crate::screen::{Cell, Screen};

mod file;
mod found;
mod plan;

use plan::{Act, Comparison, Plan, Step};

/// What came of it.
#[derive(Serialize)]
struct Applied<'a> {
    #[serde(flatten)]
    plan: &'a Plan,
    is_done: bool,
    /// Those of new people, which nobody can see again.
    keys: BTreeMap<String, String>,
}

/// Either of what a cluster says to a change.
#[derive(Deserialize)]
struct Answer {
    key: Option<String>,
}

pub(crate) fn run(arguments: &Arguments, screen: Screen) -> Result<()> {
    let wanted = file::read(Path::new(arguments.value("FILE")))?;
    let place = arguments.get("--in").unwrap_or_default();
    let place = place.parse().map_err(|error| {
        Failure::typing(format!("--in: {error}"), "It looks like `support/eu`.")
    })?;
    let client = Client::open(arguments)?;
    let plan = Comparison::new(&client, place).run(&wanted)?;
    let is_done = arguments.get("--dry-run").is_none() && !plan.changes.is_empty();
    let mut keys = BTreeMap::new();
    if is_done {
        eprintln!("{}\n", describe(&plan, screen));
        ask::confirm(
            arguments,
            &format!("Make these {} changes?", plan.changes.len()),
        )?;
        keys = make(&client, &plan)?;
    }
    let applied = Applied {
        plan: &plan,
        is_done,
        keys,
    };
    screen.show(&applied, |applied| {
        if !is_done {
            return describe(&plan, screen);
        }
        let mut lines = vec!["Everything is as the file says.".to_owned()];
        for (name, key) in &applied.keys {
            lines.push(format!(
                "The key of {name}, which is shown only now:\n\n  {key}\n"
            ));
        }
        lines.join("\n")
    });
    Ok(())
}

fn describe(Plan { changes, left }: &Plan, screen: Screen) -> String {
    let mut text = if changes.is_empty() {
        "Everything is as the file says.".to_owned()
    } else {
        let rows = changes.iter().map(|Step { place, what, .. }| {
            let place = if place.is_empty() { "here" } else { place };
            [Cell::from(place), Cell::from(what.as_str())]
        });
        screen.table(
            ["WHERE", "WHAT IS ADDED OR CHANGED"],
            &rows.collect::<Vec<_>>(),
        )
    };
    if !left.is_empty() {
        text += "\n\nNot in the file, so they stay as they are: ";
        text += &left.join(", ");
        text += ".";
    }
    text
}

/// Makes all changes in their order. Returns the keys of people who are new.
fn make(client: &Client, plan: &Plan) -> Result<BTreeMap<String, String>> {
    // Nothing is begun before all keys are there.
    let changes = plan.changes.iter().map(|step| ready(&step.act));
    let changes = changes.collect::<Result<Vec<_>>>()?;
    let mut keys = BTreeMap::new();
    for (index, (step, change)) in plan.changes.iter().zip(&changes).enumerate() {
        let answer: Answer = client.make(change).map_err(|failure| Failure {
            what: format!("{}: {}", step.what, failure.what),
            next: match index {
                0 => failure.next,
                done => format!(
                    "{done} of {} changes are made. Correct this, and apply the file again for the others.",
                    changes.len()
                ),
            },
            ..failure
        })?;
        if let (Act::Welcome { name, .. }, Some(key)) = (&step.act, answer.key) {
            keys.insert(name.clone(), key);
        }
    }
    Ok(keys)
}

fn ready(act: &Act) -> Result<Change> {
    Ok(match act {
        Act::Make(change) | Act::Welcome { change, .. } => change.clone(),
        Act::Key { address, variable } => {
            let key = form::ToolKey {
                key: key(variable)?,
            };
            Change::with(Method::PUT, address.clone(), &key)
        }
    })
}

/// From the environment, or else from a person.
fn key(variable: &str) -> Result<String> {
    match env::var(variable) {
        Ok(key) if !key.is_empty() => Ok(key),
        _ if ask::is_someone_there() => ask::secret(&format!(
            "{variable} isn't set. Its key, which stays hidden: "
        )),
        _ => {
            let what = format!("{variable} isn't set, and nobody is there to ask for the key");
            Err(Failure::here(what, UNCHANGED))
        }
    }
}
