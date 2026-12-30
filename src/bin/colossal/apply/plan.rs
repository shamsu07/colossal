//! What has to change until a boundary is as a file says.

use colossal_core::{Digest, Name, Right};
use colossal_door::view::{Door, Member, Tool};
use colossal_door::{Hash, Limits, Part, Path, form};
use serde::Serialize;
use serde_json::{Map, Value};
use ureq::http::Method;

use super::file::Wanted;
use super::found::Found;
use crate::agents::limits_in_words;
use crate::client::{Address, Change, Client};
use crate::failure::{Failure, Kind, Result};
use crate::programs;

#[derive(Default, Serialize)]
pub(super) struct Plan {
    pub(super) changes: Vec<Step>,
    /// What is there and not in the file. It stays.
    pub(super) left: Vec<String>,
}

#[derive(Serialize)]
pub(super) struct Step {
    /// The boundary, from that of the key.
    #[serde(rename = "in")]
    pub(super) place: String,
    pub(super) what: String,
    #[serde(skip)]
    pub(super) act: Act,
}

pub(super) enum Act {
    Make(Change),
    /// Adds this person, whose key comes back.
    Welcome {
        name: String,
        change: Change,
    },
    /// Its body is still to be found: the key that this variable has, or else a person.
    Key {
        address: Address,
        variable: String,
    },
}

/// Compares one boundary, in its place, with what the file says of it, and then those inside.
pub(super) struct Comparison<'a> {
    client: &'a Client,
    place: Path,
    plan: Plan,
}

impl<'a> Comparison<'a> {
    pub(super) fn new(client: &'a Client, place: Path) -> Self {
        let plan = Plan::default();
        Self {
            client,
            place,
            plan,
        }
    }

    pub(super) fn run(mut self, wanted: &Wanted) -> Result<Plan> {
        let found = Found::read(self.client, &self.place)?;
        self.compare(wanted, &found)?;
        Ok(self.plan)
    }

    fn compare(&mut self, wanted: &Wanted, found: &Found) -> Result<()> {
        self.limits(&wanted.limits, &found.limits);
        self.keys(wanted)?;
        self.tools(wanted, found);
        for (name, file) in &wanted.programs {
            let change = programs::put(self.address(["programs", name]), file)?;
            let hash = Hash(Digest::of(&change.body));
            let what = match found.programs.get(name) {
                Some(before) if *before == Some(hash) => continue,
                Some(_) => format!("a new version of the program {name}"),
                None => format!("the program {name}"),
            };
            self.make(format!("{what}, from {}", file.display()), change);
        }
        self.leave("program", found.programs.keys(), |name| {
            wanted.programs.contains_key(name)
        });
        self.people(wanted, found)?;
        for (name, inner) in &wanted.boundaries {
            self.inside(name, inner, found)?;
        }
        self.leave("boundary", found.boundaries.iter(), |name| {
            wanted.boundaries.contains_key(name)
        });
        self.doors(wanted, found);
        Ok(())
    }

    /// Those that the file leaves out stay as they are.
    fn limits(&mut self, wanted: &Limits, found: &Limits) {
        let limits = Limits {
            day: wanted.day.or(found.day),
            month: wanted.month.or(found.month),
            all: wanted.all.or(found.all),
            agents: wanted.agents.or(found.agents),
            bytes: wanted.bytes.or(found.bytes),
            steps: wanted.steps.or(found.steps),
        };
        if limits != *found {
            let (before, now) = (limits_in_words(found), limits_in_words(&limits));
            let address = self.address(["boundary", "limits"]);
            let change = Change::with(Method::PUT, address, &limits);
            self.make(format!("limits: {now} (before: {before})"), change);
        }
    }

    /// Nobody can read a key again, so one that is there stays.
    fn keys(&mut self, wanted: &Wanted) -> Result<()> {
        for (name, variable) in &wanted.keys {
            let address = self.address(["tool-keys", name]);
            if !self.is_there(&address)? {
                let variable = variable.clone();
                let what = format!("the key {name}, from {variable}");
                self.add(what, Act::Key { address, variable });
            }
        }
        Ok(())
    }

    /// A key can't be looked at, but the cluster says whether it could be removed.
    fn is_there(&self, key: &Address) -> Result<bool> {
        let removal = Change::new(Method::DELETE, key.clone().with("dry-run", ""));
        match self.client.make::<Value>(&removal) {
            Ok(_) => Ok(true),
            Err(failure) if failure.kind == Kind::Missing => Ok(false),
            Err(failure) => Err(failure),
        }
    }

    fn tools(&mut self, wanted: &Wanted, found: &Found) {
        for (name, tool) in &wanted.tools {
            let what = match found.tools.tools.get(name) {
                Some(before) if before == tool => continue,
                Some(before) => format!("the tool {name}: {}", differences(before, tool)),
                None => format!("the tool {name}, at {}", tool.address),
            };
            let change = Change::with(Method::PUT, self.address(["tools", name]), tool);
            self.make(what, change);
        }
        self.leave("tool", found.tools.tools.keys(), |name| {
            wanted.tools.contains_key(name)
        });
        for tool in &wanted.hand {
            if !found.tools.handed.contains_key(tool) {
                let form = form::Tool { tool: tool.clone() };
                let address = self.address(["boundary", "hand"]);
                let change = Change::with(Method::POST, address, &form);
                self.make(
                    format!("may use the tool {tool} of the boundary around it"),
                    change,
                );
            }
        }
    }

    /// They come last, when all boundaries are there that they are for.
    fn doors(&mut self, wanted: &Wanted, found: &Found) {
        for door in &wanted.doors {
            if !found.doors.contains(door) {
                let address = self.address(["boundary", "doors", "open"]);
                let change = Change::with(Method::POST, address, door);
                self.make(format!("a door {}", way(door)), change);
            }
        }
        let ways: Vec<_> = found.doors.iter().map(way).collect();
        self.leave("door", ways.iter(), |name| {
            wanted.doors.iter().any(|door| way(door) == name)
        });
    }

    fn people(&mut self, wanted: &Wanted, found: &Found) -> Result<()> {
        for (name, rights) in &wanted.people {
            match found.people.get(name) {
                None => {
                    let person = form::NewPerson {
                        name: name.clone(),
                        rights: rights.clone(),
                        secret_hash: None,
                    };
                    let address = self.address(["people"]);
                    let change = Change::with(Method::POST, address, &person);
                    let what = format!("{name}, who may {}", in_words(rights));
                    let name = name.clone();
                    self.add(what, Act::Welcome { name, change });
                }
                Some(before) if is_same(before, rights) => {}
                Some(before) => {
                    let what = format!(
                        "{name} may {} there, and not what the file says",
                        in_words(before)
                    );
                    let next =
                        "Rights can't change. Remove that person, and the file adds them again.";
                    return Err(Failure::new(Kind::Refused, what, next));
                }
            }
        }
        self.leave("person", found.people.keys(), |name| {
            wanted.people.contains_key(name)
        });
        Ok(())
    }

    fn inside(&mut self, name: &str, inner: &Wanted, found: &Found) -> Result<()> {
        let is_new = !found.boundaries.contains(name);
        if is_new {
            let form = form::NewBoundary {
                name: name.to_owned(),
                limits: Limits::default(),
            };
            let change = Change::with(Method::POST, self.address(["boundaries"]), &form);
            self.make(format!("the boundary {name}"), change);
        }
        let inside = self.place.with(Part::Boundary(Name(name.to_owned())));
        let around = std::mem::replace(&mut self.place, inside);
        let found = if is_new {
            Found::nothing()
        } else {
            Found::read(self.client, &self.place)?
        };
        self.compare(inner, &found)?;
        self.place = around;
        Ok(())
    }

    fn address<const N: usize>(&self, parts: [&str; N]) -> Address {
        let address = Address::new(parts);
        if self.place.is_home() {
            address
        } else {
            address.with("in", &self.place.to_string())
        }
    }

    fn make(&mut self, what: String, change: Change) {
        self.add(what, Act::Make(change));
    }

    fn add(&mut self, what: String, act: Act) {
        let place = self.place.to_string();
        self.plan.changes.push(Step { place, what, act });
    }

    fn leave<'n>(
        &mut self,
        kind: &str,
        names: impl Iterator<Item = &'n String>,
        is_wanted: impl Fn(&str) -> bool,
    ) {
        let place = if self.place.is_home() {
            String::new()
        } else {
            format!(" in {}", self.place)
        };
        let left = names.filter(|name| !is_wanted(name));
        let left = left.map(|name| format!("{kind} {name}{place}"));
        self.plan.left.extend(left);
    }
}

fn is_same(some: &[Right], others: &[Right]) -> bool {
    some.iter().all(|right| others.contains(right))
        && others.iter().all(|right| some.contains(right))
}

fn in_words(rights: &[Right]) -> String {
    let words = rights.iter().map(|right| match right {
        Right::Read => "read",
        Right::Write => "write",
        Right::Operate => "operate",
        Right::Build => "build",
        Right::Rule => "rule",
    });
    words.collect::<Vec<_>>().join(", ")
}

/// Whom a door is for.
fn way(door: &Door) -> String {
    match door {
        Door::Among => "between all that are inside".to_owned(),
        Door::Between {
            from: Member(from),
            to: Member(to),
        } => format!("from {from} to {to}"),
        Door::Out { from: Member(from) } => format!("from {from} to the outside"),
        Door::In {
            to: Member(to),
            from: None,
        } => format!("from the outside to {to}"),
        Door::In {
            to: Member(to),
            from: Some(from),
        } => format!("from {from}, which is outside, to {to}"),
    }
}

/// Each field that isn't the same, with what it was and what it will be.
fn differences(before: &Tool, now: &Tool) -> String {
    let fields = |tool| match serde_json::to_value(tool) {
        Ok(Value::Object(fields)) => fields,
        _ => Map::new(),
    };
    let (before, now) = (fields(before), fields(now));
    let mut names: Vec<_> = before.keys().chain(now.keys()).collect();
    names.sort();
    names.dedup();
    let changed = names
        .into_iter()
        .filter(|name| before.get(*name) != now.get(*name));
    let changed = changed.map(|name| {
        let value = |fields: &Map<String, Value>| {
            fields
                .get(name)
                .map_or_else(|| "nothing".to_owned(), Value::to_string)
        };
        format!("{name} from {} to {}", value(&before), value(&now))
    });
    changed.collect::<Vec<_>>().join(", ")
}
