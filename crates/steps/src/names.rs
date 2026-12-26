//! What programs call others, as the core knows them.

use std::io;

use colossal_core::{AgentId, AgentRef, CodeVersion, Name, Rows, helper_id};

/// The agent that a program means: one by its id, or a helper of its own by its name. If it has no
/// such helper, a message comes back.
pub(crate) fn agent(rows: &dyn Rows, maker: AgentRef, to: &str) -> io::Result<AgentId> {
    let is_id = to.len() == 32 && to.bytes().all(|byte| byte.is_ascii_hexdigit());
    match is_id.then(|| u128::from_str_radix(to, 16).ok()).flatten() {
        Some(id) => Ok(AgentId(id)),
        None => helper_id(rows, maker, &Name::from(to)),
    }
}

/// Programs have no names yet, but numbers.
pub(crate) fn program(name: &str) -> Option<CodeVersion> {
    name.parse().ok().map(CodeVersion)
}
