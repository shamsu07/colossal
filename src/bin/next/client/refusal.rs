//! What a cluster says in place of an answer, and what someone can do about it.

use std::time::Duration;

use colossal_door::Code;
use serde::Deserialize;
use ureq::Body;
use ureq::http::Response;

use super::{AGAIN, Said};
use crate::failure::{Failure, Kind, UNCHANGED};
use crate::screen::line;

/// The JSON of whatever goes wrong at the cluster.
#[derive(Deserialize)]
pub(super) struct Wrong {
    error: Problem,
}

#[derive(Deserialize)]
struct Problem {
    code: String,
    message: String,
}

pub(super) fn read(mut answer: Response<Body>) -> Said {
    let status = answer.status().as_u16();
    let after = answer.headers().get("retry-after");
    let after = after.and_then(|seconds| seconds.to_str().ok()?.parse().ok());
    let after = after.map_or(AGAIN, Duration::from_secs);
    let text = answer.body_mut().read_to_string().unwrap_or_default();
    match serde_json::from_str(&text) {
        Ok(Wrong { error }) => error.sort(status, after),
        Err(_) => Said::Nothing(format!("something that isn't Colossal says {status}")),
    }
}

impl Wrong {
    /// What it says at the end of a stream, unless another machine may say more.
    pub(super) fn last(self) -> Option<Failure> {
        let code = Code::ALL.iter().find(|code| code.word() == self.error.code);
        match self
            .error
            .sort(code.map_or(500, |code| code.status()), AGAIN)
        {
            Said::No(failure) => Some(failure),
            Said::NotNow { .. } | Said::Nothing(_) | Said::Answer(_) => None,
        }
    }
}

impl Problem {
    fn sort(self, status: u16, after: Duration) -> Said {
        let Self { code, message } = self;
        let mut known = Code::ALL.iter().copied();
        let known = known.find(|known| known.word() == code && known.status() == status);
        let kind = match status {
            401 | 403 => Kind::Denied,
            404 => Kind::Missing,
            // It can't change by itself.
            507 => Kind::Refused,
            408 | 429 | 500.. => {
                let why = match known {
                    // The sentence is for whoever sends requests by hand.
                    Some(Code::AskAgain) => "it runs, but doesn't reach enough of the others",
                    _ => &message,
                };
                let why = why.to_owned();
                return Said::NotNow { why, after };
            }
            _ => Kind::Refused,
        };
        let next = known.map_or("The cluster is newer than this program.", next);
        let failure = Failure::new(kind, line(&message), next);
        Said::No(Failure {
            code: known.map_or(failure.code, Code::word),
            ..failure
        })
    }
}

/// What to do about it.
fn next(code: Code) -> &'static str {
    match code {
        Code::NoKey => "Is it the right cluster? `colossal use NAME --url URL` takes another key.",
        Code::NoRight => "Ask someone with the right `rule` there for a key that may do this.",
        Code::Private => "Only those who are at home there can.",
        Code::NoBoundary => "`--in` names the boundary, as seen from the one of your key.",
        Code::NoAgent => {
            "`colossal agents` lists them, and `--in PLACE` looks in another boundary."
        }
        Code::NoProgram => "`colossal deploy FILE` puts one there.",
        Code::NoVersion => "An old one is kept for two weeks. Deploy its file again.",
        Code::NoTool | Code::NoToolKey => "`colossal apply FILE` puts tools and their keys.",
        Code::NoValue | Code::NoPerson => "Look at how it is written.",
        Code::NoRequest => {
            "One is forgotten an hour after its answer, and only its own key finds it."
        }
        Code::NoCall | Code::OtherRequest | Code::OtherTool | Code::Past => {
            "Someone else was faster. `colossal stuck` shows what is left."
        }
        Code::Held => "`colossal resume` lets it go on.",
        Code::InUse => "Give its agents another program first, or end them.",
        Code::RequestReused => "Leave out `--id` to send it as a new one.",
        Code::RequestExpired => "Look whether it happened before you do it again.",
        Code::KeyShown => "Remove that person and add them again.",
        Code::NoRoom | Code::TooManyAgents => {
            "Raise that limit with `colossal apply`, or end agents that nobody needs."
        }
        Code::Full => {
            "End agents that nobody needs, or give the machines larger disks. `colossal status` shows which are full."
        }
        Code::NoRoute | Code::WrongMethod => {
            "This program and the cluster are of different versions."
        }
        Code::BadRequest
        | Code::BadName
        | Code::BadTool
        | Code::BadToolKey
        | Code::BadProgram
        | Code::TooLarge
        | Code::TooDeep
        | Code::TooManyTools
        | Code::TooManyToolKeys
        | Code::Exists
        | Code::NameMeets
        | Code::RunsOthersPrograms
        | Code::NoOwnTools
        | Code::NotHeld
        | Code::WrongState
        | Code::NotInside
        | Code::MadeByAgent
        | Code::OwnKey
        | Code::NotInCharge => UNCHANGED,
        Code::TooSlow | Code::TooMany | Code::Broken | Code::Busy | Code::AskAgain => "Try again.",
    }
}
