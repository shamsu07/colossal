//! Who has which tools, worked out from the outermost boundary inwards.

use std::collections::{BTreeMap, BTreeSet};

use crate::{
    Boundary, BoundaryId, Found, Handed, Key, Lock, Name, NoCall, OwnTool, Part, Privacy, Row,
    Section, find_tool,
};

use super::State;

/// What a boundary has under each name, or why it can't use it.
type Tools = BTreeMap<Name, Result<Found, NoCall>>;

pub(super) fn check_tools(state: &State) {
    let all = all_tools(state);
    for (key, row) in state {
        let (Key::Agent(agent, Part::Head), Row::Agent(head)) = (key, row) else {
            continue;
        };
        let own = &all[&head.boundary];
        let names: BTreeSet<&Name> = all.values().flat_map(BTreeMap::keys).collect();
        for name in names {
            let right = own.get(name).cloned().unwrap_or(Err(NoCall::UnknownTool));
            let address = match &right {
                Ok(found) => found.tool.address.to_string(),
                Err(_) => "https://nowhere.test/".to_owned(),
            };
            let found = find_tool(state, *agent, &address, Some(name)).unwrap();
            assert_eq!(found, right, "10: {name:?} of {agent}");
        }
    }
}

/// Every boundary's tools. A boundary has a higher id than the one around it.
fn all_tools(state: &State) -> BTreeMap<BoundaryId, Tools> {
    let mut all: BTreeMap<BoundaryId, Tools> = BTreeMap::new();
    // Where whoever is at home may bring tools of their own.
    let mut free = BTreeSet::new();
    let mut boundaries: Vec<(BoundaryId, &Boundary)> = state
        .iter()
        .filter_map(|(key, row)| match (key, row) {
            (Key::Boundary(id, Section::Head), Row::Boundary(boundary)) => Some((*id, &**boundary)),
            _ => None,
        })
        .collect();
    boundaries.sort_by_key(|(id, _)| *id);
    for (id, boundary) in boundaries {
        let is_free = boundary
            .parent
            .is_none_or(|around| boundary.own_tools == Lock::Open && free.contains(&around));
        if is_free {
            free.insert(id);
        }
        let mut tools = Tools::new();
        for (name, handed) in handed(state, id) {
            let around = boundary.parent.and_then(|around| all[&around].get(name));
            let tool = around.cloned().unwrap_or(Err(NoCall::UnknownTool));
            tools.insert(name.clone(), agreed(boundary.privacy, handed, tool));
        }
        for (name, own) in own(state, id) {
            let found = Found {
                name: name.clone(),
                owner: id,
                tool: own.tool.clone(),
            };
            let is_allowed = free.contains(&own.from);
            let found = is_allowed.then_some(found).ok_or(NoCall::NotAllowed);
            tools.insert(name.clone(), found);
        }
        all.insert(id, tools);
    }
    all
}

fn agreed(privacy: Privacy, handed: &Handed, tool: Result<Found, NoCall>) -> Result<Found, NoCall> {
    match (privacy, &handed.accepted) {
        (Privacy::Shared, _) => tool,
        (Privacy::Private | Privacy::Shown, None) => Err(NoCall::NotAccepted),
        (Privacy::Private | Privacy::Shown, Some(line)) => {
            let mut found = tool?;
            if found.owner != line.owner {
                return Err(NoCall::NotAccepted);
            }
            found.tool.address = line.address.clone();
            found.tool.key.clone_from(&line.key);
            Ok(found)
        }
    }
}

fn handed(state: &State, boundary: BoundaryId) -> impl Iterator<Item = (&Name, &Handed)> {
    state.iter().filter_map(move |(key, row)| match (key, row) {
        (Key::Boundary(id, Section::Handed(name)), Row::Handed(handed)) if *id == boundary => {
            Some((name, handed))
        }
        _ => None,
    })
}

fn own(state: &State, boundary: BoundaryId) -> impl Iterator<Item = (&Name, &OwnTool)> {
    state.iter().filter_map(move |(key, row)| match (key, row) {
        (Key::Boundary(id, Section::Tool(name)), Row::Tool(own)) if *id == boundary => {
            Some((name, own))
        }
        _ => None,
    })
}
