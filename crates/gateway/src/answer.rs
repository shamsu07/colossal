//! What came back, and the bytes that the core keeps of it.

use serde::{Deserialize, Serialize};

use crate::bytes::{Unreadable, decode, encode};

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
    #[error("the address belongs to a private network, or to the machine itself")]
    Private,
}

impl Answer {
    pub fn encode(&self) -> Vec<u8> {
        encode(self)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, Unreadable> {
        decode(bytes)
    }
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
            Answer::Refused(Refusal::Private),
        ] {
            assert_eq!(Answer::decode(&answer.encode()), Ok(answer));
        }
        assert_eq!(Answer::decode(&[]), Err(Unreadable));
    }
}
