//! Everything that can go wrong for whoever asks: a word for programs, a status, and a sentence that
//! names the thing and where it is. All words are here.
//!
//! What someone may not know about has to sound as if it were not there. The core sees to that with
//! its refusals. So nothing may be added here that the asker didn't say themself.

use std::fmt;

use colossal_core::{Name, Place, Refusal};
use serde::{Deserialize, Serialize};

use crate::name::Path;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    pub code: Code,
    pub message: String,
    /// The boundary or agent that has the limit, or in which the thing was looked for.
    pub place: Option<Path>,
}

/// Declares the codes, each with its word and status.
macro_rules! codes {
    ($($(#[$note:meta])* $code:ident = $word:literal, $status:literal;)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum Code {
            $($(#[$note])* $code,)*
        }

        impl Code {
            pub const ALL: &[Self] = &[$(Self::$code,)*];

            /// For programs. It never changes.
            pub fn word(self) -> &'static str {
                match self {
                    $(Self::$code => $word,)*
                }
            }

            pub fn status(self) -> u16 {
                match self {
                    $(Self::$code => $status,)*
                }
            }
        }
    };
}

codes! {
    BadRequest = "bad_request", 400;
    BadName = "bad_name", 400;
    BadTool = "bad_tool", 400;
    BadToolKey = "bad_tool_key", 400;
    BadProgram = "bad_program", 400;
    /// No key, or a wrong one. But for the status it looks like [`Self::NoRight`].
    NoKey = "denied", 401;
    NoRight = "denied", 403;
    Private = "private", 403;
    NoRoute = "no_route", 404;
    NoBoundary = "no_boundary", 404;
    NoAgent = "no_agent", 404;
    NoProgram = "no_program", 404;
    NoVersion = "no_version", 404;
    NoTool = "no_tool", 404;
    NoToolKey = "no_tool_key", 404;
    NoValue = "no_value", 404;
    NoPerson = "no_person", 404;
    NoRequest = "no_request", 404;
    NoCall = "no_call", 404;
    WrongMethod = "wrong_method", 405;
    TooSlow = "too_slow", 408;
    Exists = "exists", 409;
    NameMeets = "name_meets", 409;
    InUse = "in_use", 409;
    RunsOthersPrograms = "runs_others_programs", 409;
    OtherTool = "other_tool", 409;
    NoOwnTools = "no_own_tools", 409;
    OtherRequest = "other_request", 409;
    Held = "held", 409;
    NotHeld = "not_held", 409;
    Past = "past", 409;
    WrongState = "wrong_state", 409;
    NotInside = "not_inside", 409;
    MadeByAgent = "made_by_agent", 409;
    OwnKey = "own_key", 409;
    NotInCharge = "not_in_charge", 409;
    KeyShown = "key_shown", 409;
    RequestReused = "request_reused", 409;
    RequestExpired = "request_expired", 409;
    TooDeep = "too_deep", 409;
    TooManyAgents = "too_many_agents", 409;
    TooManyTools = "too_many_tools", 409;
    TooManyToolKeys = "too_many_tool_keys", 409;
    NoRoom = "no_room", 409;
    TooLarge = "too_large", 413;
    /// One key has more requests under way than its share.
    TooMany = "too_many", 429;
    /// A fault of ours.
    Broken = "broken", 500;
    Busy = "busy", 503;
    /// Nobody can say what became of it.
    AskAgain = "ask_again", 503;
    Full = "full", 507;
}

/// What someone asked about, in their own words.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct About {
    /// The boundary that they named.
    pub place: Path,
    /// What they named in it, if they did.
    pub name: Name,
}

/// Where a limit is that someone met.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Level {
    Inside(Path),
    /// Around the boundary in which they are at home, about which they learn nothing.
    Around,
}

impl Problem {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            place: None,
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(Code::BadRequest, message)
    }

    /// Whatever is wrong with someone's key, they hear the same.
    pub fn denied(code: Code) -> Self {
        Self::new(code, "there is no key, or it doesn't allow this")
    }

    pub fn busy() -> Self {
        Self::new(
            Code::Busy,
            "too much is under way, so nothing was done this time",
        )
    }

    pub fn full() -> Self {
        let message = "the disks of this cluster are nearly full, so nothing new begins";
        Self::new(Code::Full, message)
    }

    pub fn ask_again() -> Self {
        let message = "nobody can say now what became of this, so ask again under the same id";
        Self::new(Code::AskAgain, message)
    }

    /// The core's refusal of something. `level` is asked where a place is that the refusal names.
    pub fn refused(refusal: Refusal, about: &About, level: impl FnOnce(Place) -> Level) -> Self {
        let code = Code::of(refusal);
        let (what, at) = match refusal {
            Refusal::NoRight(_) => return Self::denied(code),
            Refusal::NoRoom(at) => ("no room is left", at),
            Refusal::TooManyAgents(at) => ("the number of agents is reached", at),
            other => {
                return Self {
                    place: Some(about.place.clone()),
                    ..Self::new(code, format!("{other}{about}"))
                };
            }
        };
        let (place, words) = match level(at) {
            Level::Inside(path) if path.is_home() => (Some(path), "your boundary".to_owned()),
            Level::Inside(path) => (Some(path.clone()), path.to_string()),
            Level::Around => (None, "a boundary around yours".to_owned()),
        };
        Self {
            place,
            ..Self::new(code, format!("{what} in {words}"))
        }
    }
}

impl Code {
    fn of(refusal: Refusal) -> Self {
        match refusal {
            Refusal::NoBoundary => Self::NoBoundary,
            Refusal::BadName => Self::BadName,
            Refusal::BoundaryExists | Refusal::AgentExists => Self::Exists,
            Refusal::NotInside => Self::NotInside,
            Refusal::MadeByAgent => Self::MadeByAgent,
            Refusal::NoPerson => Self::NoPerson,
            Refusal::NoRight(_) => Self::NoRight,
            Refusal::Private => Self::Private,
            Refusal::OwnKey => Self::OwnKey,
            Refusal::NotInCharge => Self::NotInCharge,
            Refusal::TooDeep => Self::TooDeep,
            Refusal::RequestReused => Self::RequestReused,
            Refusal::RequestExpired => Self::RequestExpired,
            Refusal::NoProgram => Self::NoProgram,
            Refusal::ProgramInUse => Self::InUse,
            Refusal::RunsOthersPrograms => Self::RunsOthersPrograms,
            Refusal::OtherTool => Self::OtherTool,
            Refusal::NoOwnTools => Self::NoOwnTools,
            Refusal::OtherRequest => Self::OtherRequest,
            Refusal::NoVersion => Self::NoVersion,
            Refusal::NoTool => Self::NoTool,
            Refusal::BadTool => Self::BadTool,
            Refusal::TooManyTools => Self::TooManyTools,
            Refusal::NoToolKey => Self::NoToolKey,
            Refusal::BadToolKey => Self::BadToolKey,
            Refusal::TooManyToolKeys => Self::TooManyToolKeys,
            Refusal::NoAgent => Self::NoAgent,
            Refusal::NameMeets => Self::NameMeets,
            Refusal::TooManyAgents(_) => Self::TooManyAgents,
            Refusal::TooLarge => Self::TooLarge,
            Refusal::NoRoom(_) => Self::NoRoom,
            Refusal::Held => Self::Held,
            Refusal::NotHeld => Self::NotHeld,
            Refusal::Stale => Self::Past,
            Refusal::NoWait | Refusal::NoAttempt => Self::NoCall,
            // Only an agent's own steps and calls are stopped or too early.
            Refusal::Stopped | Refusal::NotYet | Refusal::WrongState => Self::WrongState,
            // Nothing that comes through a door is refused for these.
            Refusal::HasBegun | Refusal::WrongEvents | Refusal::Repeated(_) => Self::Broken,
        }
    }

    /// In so many seconds it may be different.
    pub fn retry_after(self) -> Option<u32> {
        matches!(self, Self::Busy | Self::AskAgain | Self::TooMany).then_some(1)
    }
}

/// What follows a sentence without names.
impl fmt::Display for About {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.name.0.as_str(), self.place.is_home()) {
            ("", true) => Ok(()),
            ("", false) => write!(formatter, ": {}", self.place),
            (name, true) => write!(formatter, ": {name}"),
            (name, false) => write!(formatter, ": {name} in {}", self.place),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use colossal_core::{BoundaryId, Right};

    use super::*;

    const OUTERMOST: Place = Place::Boundary(BoundaryId::OUTERMOST);

    fn said(refusal: Refusal, place: &str, level: Level) -> Problem {
        let about = About {
            place: place.parse().unwrap(),
            name: "anna".into(),
        };
        Problem::refused(refusal, &about, |_| level)
    }

    #[test]
    fn every_code_is_documented_with_its_status() {
        let docs = include_str!("../../../docs/http.md");
        for code in Code::ALL {
            let (word, status) = (format!("`{}`", code.word()), code.status().to_string());
            let mut lines = docs.lines().filter(|line| line.starts_with("| "));
            let is_there = |line: &str| line.contains(&word) && line[..12].contains(&status);
            assert!(lines.any(is_there), "{code:?}");
        }
    }

    #[test]
    fn a_word_means_one_thing() {
        let words: HashSet<_> = Code::ALL.iter().map(|code| code.word()).collect();
        // Only a missing key and a missing right sound the same.
        assert_eq!(words.len(), Code::ALL.len() - 1);
        assert_eq!(Code::NoKey.word(), Code::NoRight.word());
    }

    #[test]
    fn a_refusal_names_the_thing_and_where_it_is() {
        let around = || Level::Around;
        let missing = said(Refusal::NoAgent, "support/eu", around());
        assert_eq!(missing.message, "no such agent: anna in support/eu");
        let at_home = said(Refusal::NoAgent, "", around());
        assert_eq!(at_home.message, "no such agent: anna");
        let level = Level::Inside("support".parse().unwrap());
        let full = said(Refusal::NoRoom(OUTERMOST), "support/eu", level);
        assert_eq!(full.message, "no room is left in support");
        assert_eq!(full.place, Some("support".parse().unwrap()));
    }

    #[test]
    fn whoever_meets_a_limit_around_their_home_learns_no_name() {
        let full = said(Refusal::NoRoom(OUTERMOST), "support", Level::Around);
        assert_eq!(full.message, "no room is left in a boundary around yours");
        assert_eq!(full.place, None);
    }

    #[test]
    fn a_missing_key_and_a_missing_right_differ_only_in_the_status() {
        let no_right = said(Refusal::NoRight(Right::Build), "support", Level::Around);
        let no_key = Problem::denied(Code::NoKey);
        assert_eq!(no_right.message, no_key.message);
        assert_eq!((no_key.code.status(), no_right.code.status()), (401, 403));
    }
}
