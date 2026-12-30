//! What code asks of a provider, and the bytes that the core keeps of it.

use colossal_core::RequestAddress;
use serde::{Deserialize, Serialize};

use crate::bytes::{Unreadable, decode, encode};

/// The provider gets it as it is here, but for the key. It can't be written so that two servers in a
/// row would take it for different requests.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub method: Method,
    pub address: RequestAddress,
    pub headers: Headers,
    #[serde(with = "serde_bytes")]
    pub body: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Method {
    Get,
    Head,
    Options,
    Delete,
    Post,
    Put,
    Patch,
}

/// Names in small letters and their values, in the order in which they are sent. A name may come
/// more than once.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<(String, String)>", into = "Vec<(String, String)>")]
pub struct Headers(Vec<(String, String)>);

/// What is wrong with a request's headers, in words for the author of the code that wrote them.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BadHeaders {
    #[error("a header's name is empty, or has other characters than small letters, digits and -")]
    Name,
    #[error("the header {0} has a value over 8 KB, or with other characters than plain ones")]
    Value(String),
    #[error("the header {0} is not for code to set")]
    NotForCode(String),
    #[error("there are over 100 headers")]
    TooMany,
}

/// The most headers, and the longest value of one in bytes. Servers rarely take more.
const COUNT: usize = 100;
const VALUE: usize = 8 << 10;

/// These say where a request ends or belong to the connection, and so to the gateway. Browsers don't
/// let code set them either. Without `accept-encoding`, what an answer cost can be read from it.
const NOT_FOR_CODE: [&str; 12] = [
    "accept-encoding",
    "connection",
    "content-length",
    "expect",
    "host",
    "keep-alive",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// Whether code may set the header with this name in small letters. Frameworks set some of the
/// others, and it does no harm to leave those out.
pub fn is_for_code(header: &str) -> bool {
    !NOT_FOR_CODE.contains(&header)
}

impl Request {
    pub fn encode(&self) -> Vec<u8> {
        encode(self)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, Unreadable> {
        decode(bytes)
    }
}

impl Headers {
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(name, value)| (&**name, &**value))
    }
}

impl TryFrom<Vec<(String, String)>> for Headers {
    type Error = BadHeaders;

    fn try_from(headers: Vec<(String, String)>) -> Result<Self, BadHeaders> {
        if headers.len() > COUNT {
            return Err(BadHeaders::TooMany);
        }
        for (name, value) in &headers {
            if !is_plain_name(name) {
                return Err(BadHeaders::Name);
            }
            if !is_for_code(name) {
                return Err(BadHeaders::NotForCode(name.clone()));
            }
            if !is_plain_value(value) {
                return Err(BadHeaders::Value(name.clone()));
            }
        }
        Ok(Self(headers))
    }
}

impl From<Headers> for Vec<(String, String)> {
    fn from(headers: Headers) -> Self {
        headers.0
    }
}

/// HTTP allows more. Some servers read `_` as `-`, and so `content_length` as `content-length`.
fn is_plain_name(name: &str) -> bool {
    let is_plain = |byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-');
    (1..=64).contains(&name.len()) && name.bytes().all(is_plain)
}

fn is_plain_value(value: &str) -> bool {
    let is_plain = |byte: u8| byte.is_ascii_graphic() || byte == b' ' || byte == b'\t';
    value.len() <= VALUE && value.bytes().all(is_plain) && value.trim_ascii() == value
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(name: &str, value: &str) -> Result<Headers, BadHeaders> {
        Headers::try_from(vec![(name.to_owned(), value.to_owned())])
    }

    fn request() -> Request {
        Request {
            method: Method::Post,
            address: "https://api.example.com/v1/messages?beta=true"
                .parse()
                .unwrap(),
            headers: headers("x-api-key", "tool:example").unwrap(),
            body: b"{}".to_vec(),
        }
    }

    #[test]
    fn a_request_reads_the_same_after_it_was_written() {
        let request = request();
        let bytes = request.encode();
        assert_eq!(Request::decode(&bytes), Ok(request));
        let longer = [&*bytes, b"x"].concat();
        assert_eq!(Request::decode(&longer), Err(Unreadable));
        for len in 0..bytes.len() {
            assert_eq!(Request::decode(&bytes[..len]), Err(Unreadable), "{len}");
        }
    }

    #[test]
    fn bytes_that_hold_a_forbidden_header_or_address_are_unreadable() {
        let bytes = request().encode();
        for (plain, trick) in [
            ("x-api-key", "x-api\r\nky"),
            ("tool:example", "tool:\n:tool:"),
            ("/v1/messages", "/v1/../sages"),
        ] {
            let at = bytes
                .windows(plain.len())
                .position(|window| window == plain.as_bytes())
                .unwrap();
            let mut changed = bytes.clone();
            changed[at..at + plain.len()].copy_from_slice(trick.as_bytes());
            assert_eq!(Request::decode(&changed), Err(Unreadable), "{trick:?}");
        }
    }

    #[test]
    fn headers_that_could_end_a_request_early_are_refused() {
        for name in [
            "",
            "Host",
            "a b",
            "a:",
            "a\r\nb",
            "\u{fc}",
            "content_length",
        ] {
            assert_eq!(headers(name, "1"), Err(BadHeaders::Name), "{name:?}");
        }
        for name in NOT_FOR_CODE {
            let refused = BadHeaders::NotForCode(name.to_owned());
            assert_eq!(headers(name, "1"), Err(refused));
        }
        let long = "a".repeat(VALUE + 1);
        for value in ["a\r\nb: c", "a\nb", "a\0", " a", "a\t", "\u{fc}", &long] {
            let refused = BadHeaders::Value("a".to_owned());
            assert_eq!(headers("a", value), Err(refused), "{value:?}");
        }
        for value in ["", "a b\tc", "Bearer tool:openai", &long[1..]] {
            assert!(headers("a", value).is_ok(), "{value:?}");
        }
        let many = vec![("a".to_owned(), String::new()); COUNT + 1];
        assert_eq!(Headers::try_from(many), Err(BadHeaders::TooMany));
    }
}
