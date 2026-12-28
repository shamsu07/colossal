//! What ends a command early: what is wrong, in one sentence, and what to do about it.

use std::io::{self, Write as _};
use std::{fmt, panic};

pub(crate) type Result<T, E = Failure> = std::result::Result<T, E>;

/// What to do if that is the good news.
pub(crate) const UNCHANGED: &str = "Nothing was changed.";

#[derive(Debug)]
pub(crate) struct Failure {
    pub(crate) kind: Kind,
    /// For programs. That of the cluster, if the cluster said no.
    pub(crate) code: &'static str,
    pub(crate) what: String,
    pub(crate) next: String,
}

/// Tells failures apart for scripts, which see it as the program's exit code. These never change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Something on this computer isn't as it has to be.
    Here,
    /// The command can't be read.
    Typing,
    /// No machine could say. The same command may work later.
    Away,
    /// The key is missing or wrong, or doesn't allow this.
    Denied,
    /// There is no such thing.
    Missing,
    /// The cluster said no, and will say it again.
    Refused,
    /// The agent's turn failed, or was ended.
    Failed,
    /// There is no reply yet.
    Waiting,
}

impl Kind {
    pub(crate) const ALL: [Self; 8] = [
        Self::Here,
        Self::Typing,
        Self::Away,
        Self::Denied,
        Self::Missing,
        Self::Refused,
        Self::Failed,
        Self::Waiting,
    ];

    pub(crate) fn exit_code(self) -> u8 {
        match self {
            Self::Here => 1,
            Self::Typing => 2,
            Self::Away => 3,
            Self::Denied => 4,
            Self::Missing => 5,
            Self::Refused => 6,
            Self::Failed => 7,
            Self::Waiting => 8,
        }
    }

    pub(crate) fn meaning(self) -> &'static str {
        match self {
            Self::Here => "something on this computer isn't as it has to be",
            Self::Typing => "the command can't be read",
            Self::Away => "no machine could answer, so try again later",
            Self::Denied => "the key is missing or wrong, or doesn't allow this",
            Self::Missing => "there is no such thing",
            Self::Refused => "the cluster said no",
            Self::Failed => "the agent failed, or nobody will answer",
            Self::Waiting => "there is no reply yet",
        }
    }

    /// For failures that no cluster has a word for.
    fn code(self) -> &'static str {
        match self {
            Self::Here => "here",
            Self::Typing => "typing",
            Self::Away => "away",
            Self::Denied => "denied",
            Self::Missing => "missing",
            Self::Refused => "refused",
            Self::Failed => "failed",
            Self::Waiting => "waiting",
        }
    }
}

impl Failure {
    pub(crate) fn new(kind: Kind, what: impl Into<String>, next: impl Into<String>) -> Self {
        Self {
            kind,
            code: kind.code(),
            what: what.into(),
            next: next.into(),
        }
    }

    pub(crate) fn here(what: impl Into<String>, next: impl Into<String>) -> Self {
        Self::new(Kind::Here, what, next)
    }

    pub(crate) fn typing(what: impl Into<String>, next: impl Into<String>) -> Self {
        Self::new(Kind::Typing, what, next)
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}\n{}", self.what, self.next)
    }
}

/// redb panics over some damage. The store catches that and we say it in our words, so nobody needs a
/// panic's text. One line stays, since a panic that nobody catches must not end us without a word.
pub(crate) fn put_redb_plainly() {
    let usual = panic::take_hook();
    panic::set_hook(Box::new(move |panic| {
        match panic
            .location()
            .filter(|place| place.file().contains("/redb-"))
        {
            Some(place) => {
                let _ = writeln!(
                    io::stderr(),
                    "redb gave up on the state's file, at {place}."
                );
            }
            None => usual(panic),
        }
    }));
}
