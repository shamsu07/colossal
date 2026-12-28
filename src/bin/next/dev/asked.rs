//! What a person at the terminal is asked for. A prompt that stands keeps its meaning until they answer it,
//! or a yes could count for a call that they haven't read.

use std::time::Instant;

use colossal_door::form;
use colossal_door::view::{Needs, Said, Stuck};
use ureq::http::Method;

use crate::client::{Address, Change};

/// How long a yes to a call counts, in seconds.
const YES: u64 = 3_600;

pub(super) enum Asked {
    /// Nothing. If they write something all the same, it is for the agent.
    Nothing,
    /// A message for the agent.
    Message,
    /// What this needs, which is on the screen since then.
    Need(Box<Stuck>, Instant),
    /// What isn't needed any more. The next line may still be meant for it.
    Gone,
}

impl Asked {
    /// The words before the next line.
    pub(super) fn prompt(&self) -> Option<&'static str> {
        match self {
            Self::Nothing => None,
            Self::Need(stuck, _) if matches!(stuck.needs, Needs::Decide { .. }) => {
                Some("May it go out? [y/n] ")
            }
            Self::Message | Self::Need(..) => Some("> "),
            Self::Gone => Some("Press Enter to go on. "),
        }
    }
}

/// Whether a line of text is what it needs.
pub(super) fn needs_a_line(stuck: &Stuck) -> bool {
    match stuck.needs {
        Needs::Answer { .. } | Needs::Decide { .. } => true,
        Needs::Resume { .. } | Needs::Settle { .. } => false,
    }
}

/// What a line does about it. None if it says neither yes nor no.
pub(super) fn answer(needs: &Needs, text: &str) -> Option<Change> {
    let (call, request) = match needs {
        Needs::Answer { question, .. } => {
            let address = Address::new(["questions", question]);
            let text = Said::text(text);
            return Some(Change::with(Method::POST, address, &form::Reply { text }));
        }
        Needs::Decide { call, request, .. } => (call, *request),
        Needs::Resume { .. } | Needs::Settle { .. } => return None,
    };
    let address = |what| Address::new(["calls", call, what]);
    match &*text.trim().to_lowercase() {
        "y" | "yes" => {
            let seconds = YES;
            let yes = form::Yes { request, seconds };
            Some(Change::with(Method::POST, address("agree"), &yes))
        }
        "n" | "no" => {
            let no = form::No { request };
            Some(Change::with(Method::POST, address("refuse"), &no))
        }
        _ => None,
    }
}
