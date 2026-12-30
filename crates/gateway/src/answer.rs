//! What came back, and the bytes that the core keeps of it.

use colossal_core::Millis;
use serde::{Deserialize, Serialize};

use crate::bytes::{Unreadable, decode, encode};

/// These ask to try again later: too many requests, no service, overloaded.
///
/// To a `once` call they are answers like any other. They don't prove that nothing was done: Envoy
/// and Heroku's router, among others, say 503 also when the server behind them broke off or took
/// too long. And as nobody tries such a call again, its code needs to know what the provider said.
pub(crate) const TURNED_AWAY: [u16; 3] = [429, 503, 529];
/// No provider may ask to be left alone for longer.
pub(crate) const LONGEST_PAUSE: Millis = Millis(3_600_000);

/// What the code that made a call is told.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Answer {
    Response(Response),
    /// The provider did its part, but its answer is longer than the call allowed.
    TooLong,
    /// The call never left, and never will as it is.
    Refused(Refusal),
}

/// What the provider said, a redirect or an error included.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Response {
    pub status: u16,
    /// Names in small letters and their values, in which each character stands for one byte.
    pub headers: Vec<(String, String)>,
    #[serde(with = "serde_bytes")]
    pub body: Vec<u8>,
}

/// Why the gateway won't make a call, in words for the author of the code or the tool's owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum Refusal {
    #[error("the request can't be read")]
    Unreadable,
    #[error("the tool doesn't cover the request's address")]
    NotCovered,
    #[error("a GET or HEAD request can't have a body")]
    Body,
    #[error("the address belongs to a network that the tool may not reach")]
    Network,
    #[error("the tool goes with a key, and its owner hasn't put it there")]
    NoKey,
}

impl Answer {
    pub fn encode(&self) -> Vec<u8> {
        encode(self)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, Unreadable> {
        decode(bytes)
    }

    /// How long the provider wants no more calls, if it turned this one away.
    pub fn pause(&self) -> Millis {
        match self {
            Self::Response(response) if TURNED_AWAY.contains(&response.status) => {
                retry_after(response.header("retry-after")).min(LONGEST_PAUSE)
            }
            Self::Response(_) | Self::TooLong | Self::Refused(_) => Millis(0),
        }
    }
}

/// What this header says. It may name a day as well, which nobody does who means a pause.
pub(crate) fn retry_after(value: Option<&str>) -> Millis {
    let seconds = value.and_then(|value| value.parse::<u64>().ok());
    Millis(seconds.unwrap_or(0).saturating_mul(1_000))
}

impl Response {
    /// The first value of the header with this name in small letters.
    pub fn header(&self, name: &str) -> Option<&str> {
        let mut headers = self.headers.iter();
        let (_, value) = headers.find(|(other, _)| other == name)?;
        Some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_reads_the_same_after_it_was_written() {
        let response = Response {
            status: 200,
            headers: vec![("content-type".to_owned(), "text/plain".to_owned())],
            body: b"hello".to_vec(),
        };
        assert_eq!(response.header("content-type"), Some("text/plain"));
        for answer in [
            Answer::Response(response),
            Answer::TooLong,
            Answer::Refused(Refusal::Network),
        ] {
            assert_eq!(Answer::decode(&answer.encode()), Ok(answer));
        }
        assert_eq!(Answer::decode(&[]), Err(Unreadable));
    }

    #[test]
    fn only_a_provider_that_turns_a_call_away_wants_a_pause() {
        let pause = |status, after: &str| {
            let headers = vec![("retry-after".to_owned(), after.to_owned())];
            let body = Vec::new();
            let response = Response {
                status,
                headers,
                body,
            };
            Answer::Response(response).pause()
        };
        for status in TURNED_AWAY {
            assert_eq!(pause(status, "7"), Millis(7_000));
            assert_eq!(pause(status, "Sat, 26 Dec 2026 07:28:00 GMT"), Millis(0));
            assert_eq!(pause(status, "99999999999999999"), LONGEST_PAUSE);
        }
        assert_eq!(pause(200, "7"), Millis(0));
        assert_eq!(Answer::TooLong.pause(), Millis(0));
    }
}
