//! Programs: each stays for as long as an agent has it, and knows how many do. Its versions go one
//! after the other, but for the current one.

use std::collections::BTreeMap;

use crate::{
    BoundaryId, CodeVersion, Due, Key, Part, Place, Privacy, ProgramRef, Row, Section, Stage, Task,
    Version,
};

use super::{State, levels};

pub(super) fn check_programs(state: &State) {
    let mut agents: BTreeMap<Key, u64> = BTreeMap::new();
    let mut borrowers: BTreeMap<BoundaryId, u64> = BTreeMap::new();
    for (key, row) in state {
        let (Key::Agent(agent, Part::Head), Row::Agent(head)) = (key, row) else {
            continue;
        };
        if head.stage != Stage::Ended {
            let ProgramRef { boundary, name } = head.program.clone();
            let around = levels(state, Place::Agent(*agent));
            assert!(
                around.contains(&Place::Boundary(boundary)),
                "9: {agent} has {name:?}"
            );
            for level in around
                .into_iter()
                .filter(|it| *it != Place::Boundary(boundary))
            {
                if let Place::Boundary(id) = level
                    && id > boundary
                {
                    *borrowers.entry(id).or_default() += 1;
                }
            }
            let program = Key::Boundary(boundary, Section::Program(name));
            *agents.entry(program).or_default() += 1;
        }
    }
    for (key, row) in state {
        match (key, row) {
            (Key::Boundary(id, Section::Head), Row::Boundary(head)) => {
                let borrowers = borrowers.remove(id).unwrap_or_default();
                assert_eq!(head.borrowers, borrowers, "9: who borrows in {id}");
                let is_open = head.privacy == Privacy::Shared;
                assert!(is_open || borrowers == 0, "9: code from outside {id}");
            }
            (Key::Boundary(id, Section::Program(name)), Row::Program(program)) => {
                let agents = agents.remove(key).unwrap_or_default();
                assert_eq!(program.agents, agents, "9: who has {name:?}");
                let current = version(state, *id, program.current);
                assert_eq!((&current.program, current.goes), (name, None), "9");
            }
            (Key::Boundary(id, Section::Version(code)), Row::Version(version)) => {
                check_version(state, *id, *code, version);
            }
            (Key::Boundary(id, Section::Text(code)), _) => {
                version(state, *id, *code);
            }
            _ => {}
        }
    }
    assert!(agents.is_empty(), "9: programs that are gone: {agents:?}");
}

fn version(state: &State, boundary: BoundaryId, code: CodeVersion) -> &Version {
    match state.get(&Key::Boundary(boundary, Section::Version(code))) {
        Some(Row::Version(version)) => version,
        other => panic!("9: {code:?} is {other:?}"),
    }
}

fn check_version(state: &State, boundary: BoundaryId, code: CodeVersion, version: &Version) {
    let text = Key::Boundary(boundary, Section::Text(code));
    assert!(state.contains_key(&text), "9: {code:?} has no text");
    if let Some(goes) = version.goes {
        let task = Key::Task(Task::Wake(goes, Due::DropVersion(boundary, code)));
        assert!(state.contains_key(&task), "9: {code:?} never goes");
    } else {
        let program = Key::Boundary(boundary, Section::Program(version.program.clone()));
        let is_current =
            matches!(state.get(&program), Some(Row::Program(it)) if it.current == code);
        assert!(is_current, "9: {code:?} stays for nothing");
    }
}
