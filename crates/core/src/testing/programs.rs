//! Programs: each stays for as long as an agent runs it, and knows how many do.

use std::collections::BTreeMap;

use crate::{BoundaryId, CodeVersion, Key, Part, Row, Section, Stage};

use super::{State, levels};

pub(super) fn check_programs(state: &State) {
    let mut users: BTreeMap<(BoundaryId, CodeVersion), u64> = BTreeMap::new();
    for (key, row) in state {
        let (Key::Agent(agent, Part::Head), Row::Agent(head)) = (key, row) else {
            continue;
        };
        let mut codes = match head.stage {
            Stage::Idle => vec![head.code],
            Stage::Open(turn) => vec![head.code, turn.code],
            Stage::Ended => vec![],
        };
        codes.dedup();
        for code in codes {
            let has = |level: &BoundaryId| {
                state.contains_key(&Key::Boundary(*level, Section::Program(code)))
            };
            let level = levels(state, head.boundary).into_iter().find(has);
            let level = level.unwrap_or_else(|| panic!("9: {agent} runs {code:?}, which is gone"));
            *users.entry((level, code)).or_default() += 1;
        }
    }
    for (key, row) in state {
        match (key, row) {
            (Key::Boundary(id, Section::Program(code)), Row::Program(program)) => {
                let users = users.remove(&(*id, *code)).unwrap_or_default();
                assert_eq!(program.users, users, "9: who runs {code:?}");
                let text = Key::Boundary(*id, Section::Text(*code));
                assert!(state.contains_key(&text), "9: {code:?} has no text");
            }
            (Key::Boundary(id, Section::Text(code)), _) => {
                let program = Key::Boundary(*id, Section::Program(*code));
                assert!(state.contains_key(&program), "9: a text of no program");
            }
            _ => {}
        }
    }
}
