//! What programs call others, as the core knows them.

use colossal_core::{AgentId, Name, Recipient};

/// Whom a program means: an agent by its id, or a helper of its own by its name.
pub(crate) fn recipient(to: String) -> Recipient {
    let is_id = to.len() == 32 && to.bytes().all(|byte| byte.is_ascii_hexdigit());
    match is_id.then(|| u128::from_str_radix(&to, 16).ok()).flatten() {
        Some(id) => Recipient::Agent(AgentId(id)),
        None => Recipient::Helper(Name(to)),
    }
}

/// As programs write it, too.
pub(crate) fn id(agent: AgentId) -> String {
    format!("{:032x}", agent.0)
}
