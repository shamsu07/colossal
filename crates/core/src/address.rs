//! The addresses of tools, and which requests they cover (`docs/design/kernel.md`, 3.2).
//!
//! Two programs may read the same unusual address differently, and so a request gets to where nobody
//! let it go. Here every address has one way to be written, the way that browsers write it. Any
//! other is refused, and never tidied up.

use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::event::length;

/// The longest address, in bytes. Most servers take no longer one.
const LENGTH: usize = 8 << 10;

/// Where a tool is: a scheme, a host, a port and the start of a path.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Address {
    scheme: Scheme,
    host: Host,
    port: u16,
    path: String,
}

/// Where a request goes: an address in full, and what follows its `?`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RequestAddress {
    address: Address,
    query: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Scheme {
    Https,
    Http,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Host {
    Name(String),
    V4(Ipv4Addr),
    V6(Ipv6Addr),
}

/// What is wrong with an address, in words for the author of the code that wrote it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, thiserror::Error)]
pub enum BadAddress {
    #[error("the address is over 8 KB long")]
    TooLong,
    #[error("the address doesn't start with https:// or http://")]
    Scheme,
    #[error(
        "the address's host is no plain name in small letters, and no IP address as usually written"
    )]
    Host,
    #[error("the address's port is no plain number from 1 to 65535")]
    Port,
    #[error(
        "the address's path has empty parts, dots as parts, or characters that are encoded wrongly or needlessly"
    )]
    Path,
    #[error("the address has characters after its ? that must be encoded")]
    Query,
}

impl Address {
    /// Whether a request goes to this scheme, host and port, and to this path or one below it: `/v1`
    /// covers `/v1/messages`, but not `/v1beta`.
    pub fn covers(&self, request: &RequestAddress) -> bool {
        let other = &request.address;
        let is_same_server =
            (self.scheme, &self.host, self.port) == (other.scheme, &other.host, other.port);
        let is_below = other.path.strip_prefix(&self.path).is_some_and(|rest| {
            rest.is_empty() || rest.starts_with('/') || self.path.ends_with('/')
        });
        is_same_server && is_below
    }

    pub(crate) fn bytes(&self) -> u64 {
        length(self.to_string().as_bytes())
    }
}

impl RequestAddress {
    /// The scheme, host and port, as in `https://api.example.com`.
    pub fn server(&self) -> String {
        let server = Address {
            path: String::new(),
            ..self.address.clone()
        };
        server.to_string()
    }

    /// From the first `/` on, without the query.
    pub fn path(&self) -> &str {
        &self.address.path
    }
}

impl FromStr for Address {
    type Err = BadAddress;

    fn from_str(text: &str) -> Result<Self, BadAddress> {
        if text.len() > LENGTH {
            return Err(BadAddress::TooLong);
        }
        let (scheme, rest) = if let Some(rest) = text.strip_prefix("https://") {
            (Scheme::Https, rest)
        } else if let Some(rest) = text.strip_prefix("http://") {
            (Scheme::Http, rest)
        } else {
            return Err(BadAddress::Scheme);
        };
        let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        let end_of_host = if authority.starts_with('[') {
            authority.find(']').map(|bracket| bracket + 1)
        } else {
            authority.find(':')
        };
        let (host, port) = authority.split_at(end_of_host.unwrap_or(authority.len()));
        let host = host.parse()?;
        let port = if port.is_empty() {
            scheme.usual_port()
        } else {
            parse_port(port.strip_prefix(':').ok_or(BadAddress::Host)?)?
        };
        if !is_plain_path(path) {
            return Err(BadAddress::Path);
        }
        Ok(Self {
            scheme,
            host,
            port,
            path: if path.is_empty() { "/" } else { path }.to_owned(),
        })
    }
}

impl FromStr for RequestAddress {
    type Err = BadAddress;

    fn from_str(text: &str) -> Result<Self, BadAddress> {
        if text.len() > LENGTH {
            return Err(BadAddress::TooLong);
        }
        let (address, query) = match text.split_once('?') {
            Some((address, query)) => (address, Some(query)),
            None => (text, None),
        };
        let address = address.parse()?;
        if !query.unwrap_or_default().bytes().all(is_plain_in_query) {
            return Err(BadAddress::Query);
        }
        Ok(Self {
            address,
            query: query.map(str::to_owned),
        })
    }
}

impl Scheme {
    fn usual_port(self) -> u16 {
        match self {
            Self::Https => 443,
            Self::Http => 80,
        }
    }
}

impl FromStr for Host {
    type Err = BadAddress;

    fn from_str(text: &str) -> Result<Self, BadAddress> {
        if let Some(number) = text.strip_prefix('[') {
            let number = number.strip_suffix(']').ok_or(BadAddress::Host)?;
            let ip: Ipv6Addr = number.parse().map_err(|_| BadAddress::Host)?;
            let is_usual = ip.to_string() == number;
            return is_usual.then_some(Self::V6(ip)).ok_or(BadAddress::Host);
        }
        // Many programs read `127.1`, `0x7f000001` and `2130706433` as numbers. No name on the
        // internet ends in a part like that.
        let last = text.rsplit('.').next().unwrap_or_default();
        if last.starts_with(|first: char| first.is_ascii_digit()) {
            return text.parse().map(Self::V4).map_err(|_| BadAddress::Host);
        }
        let is_name = text.len() <= 253 && text.split('.').all(is_plain_label);
        is_name
            .then(|| Self::Name(text.to_owned()))
            .ok_or(BadAddress::Host)
    }
}

fn is_plain_label(label: &str) -> bool {
    let is_plain = |byte: u8| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-');
    (1..=63).contains(&label.len())
        && label.bytes().all(is_plain)
        && !label.starts_with('-')
        && !label.ends_with('-')
}

fn parse_port(text: &str) -> Result<u16, BadAddress> {
    let is_plain = !text.starts_with('0') && text.bytes().all(|byte| byte.is_ascii_digit());
    let port = is_plain.then(|| text.parse().ok()).flatten();
    port.ok_or(BadAddress::Port)
}

fn is_plain_path(path: &str) -> bool {
    !path.contains("//") && path.split('/').all(is_plain_part)
}

/// Some servers read `..;` and other things that begin with two dots as the way up.
fn is_plain_part(part: &str) -> bool {
    part != "." && !part.starts_with("..") && has_plain_characters(part)
}

/// Whether nothing is encoded that needn't be, and nothing that would say something else to a server
/// which decodes it early or twice. What is encoded is UTF-8, in which no `/` can hide.
fn has_plain_characters(part: &str) -> bool {
    let mut decoded = Vec::with_capacity(part.len());
    let mut rest = part.bytes();
    while let Some(byte) = rest.next() {
        if byte != b'%' {
            if !is_plain_in_path(byte) {
                return false;
            }
            decoded.push(byte);
            continue;
        }
        let (Some(high), Some(low)) = (hex(rest.next()), hex(rest.next())) else {
            return false;
        };
        let byte = high << 4 | low;
        if byte.is_ascii_alphanumeric() || byte.is_ascii_control() || b"./\\%".contains(&byte) {
            return false;
        }
        decoded.push(byte);
    }
    std::str::from_utf8(&decoded).is_ok()
}

fn hex(digit: Option<u8>) -> Option<u8> {
    let digit = char::from(digit?).to_digit(16)?;
    u8::try_from(digit).ok()
}

/// All that a path may hold, but for `;`, after which some servers cut off a part.
fn is_plain_in_path(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"-._~!$&'()*+,=:@".contains(&byte)
}

/// All that browsers leave as it is, but for `\`.
fn is_plain_in_query(byte: u8) -> bool {
    byte.is_ascii_graphic() && !b"\"#<>\\".contains(&byte)
}

impl TryFrom<String> for Address {
    type Error = BadAddress;

    fn try_from(text: String) -> Result<Self, BadAddress> {
        text.parse()
    }
}

impl TryFrom<String> for RequestAddress {
    type Error = BadAddress;

    fn try_from(text: String) -> Result<Self, BadAddress> {
        text.parse()
    }
}

impl From<Address> for String {
    fn from(address: Address) -> Self {
        address.to_string()
    }
}

impl From<RequestAddress> for String {
    fn from(address: RequestAddress) -> Self {
        address.to_string()
    }
}

impl fmt::Display for Address {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}://{}", self.scheme, self.host)?;
        if self.port != self.scheme.usual_port() {
            write!(formatter, ":{}", self.port)?;
        }
        formatter.write_str(&self.path)
    }
}

impl fmt::Display for RequestAddress {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.address.fmt(formatter)?;
        match &self.query {
            Some(query) => write!(formatter, "?{query}"),
            None => Ok(()),
        }
    }
}

impl fmt::Display for Scheme {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Https => "https",
            Self::Http => "http",
        })
    }
}

impl fmt::Display for Host {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Name(name) => formatter.write_str(name),
            Self::V4(ip) => ip.fmt(formatter),
            Self::V6(ip) => write!(formatter, "[{ip}]"),
        }
    }
}

#[cfg(test)]
mod tests;
