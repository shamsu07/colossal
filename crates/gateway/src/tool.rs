//! What a gateway knows of a tool, and the tool's key: it goes into one header of each request, and
//! nothing that comes back holds it.
//!
//! Code writes `tool:NAME` where the key goes. A provider that sends the key back in another form,
//! such as reversed, can't be kept from it, since it has the key anyway.

use std::borrow::Cow;
use std::{fmt, mem};

use colossal_core::Address;
use memchr::memmem;
use serde::{Deserialize, Serialize};

use crate::network::Network;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tool {
    pub name: String,
    /// Requests may only go here and below.
    pub address: Address,
    pub network: Network,
    pub secret: Option<Secret>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Secret {
    /// The header, in small letters, that the key goes into. In others `tool:NAME` stays as it is.
    pub header: String,
    pub key: Key,
}

/// It can't be printed by accident.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Key(String);

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("a key has 8 to 4096 plain characters without spaces")]
pub struct BadKey;

const PLACE_OF_KEY: &str = "tool:";

/// The name of the tool whose key code asks for in a header's value: `NAME` in `tool:NAME` and in
/// `Bearer tool:NAME`.
pub fn tool_of_key(value: &str) -> Option<&str> {
    let after_a_word = || Some(value.split_once(' ')?.1.trim_start());
    let whole = value.strip_prefix(PLACE_OF_KEY);
    whole.or_else(|| after_a_word()?.strip_prefix(PLACE_OF_KEY))
}

/// Takes a tool's key out of what comes back in parts.
pub(crate) struct Scrubber<'a> {
    secret: Option<(&'a [u8], memmem::Finder<'a>)>,
    placeholder: String,
    /// The last bytes so far, if a key may begin with them.
    held: Vec<u8>,
}

impl Tool {
    fn placeholder(&self) -> String {
        format!("{PLACE_OF_KEY}{}", self.name)
    }

    /// Puts the key where a request's header asks for it: as the whole value, or after a word such
    /// as `Bearer`.
    pub(crate) fn fill<'a>(&self, name: &str, value: &'a str) -> Cow<'a, str> {
        if let Some(Secret { header, key }) = &self.secret
            && header == name
            && let Some(start) = value.strip_suffix(&self.placeholder())
            && (start.is_empty() || start.ends_with(' '))
        {
            return Cow::Owned(format!("{start}{}", key.0));
        }
        Cow::Borrowed(value)
    }

    pub(crate) fn scrubber(&self) -> Scrubber<'_> {
        let key = self.secret.as_ref().map(|secret| secret.key.0.as_bytes());
        Scrubber {
            secret: key.map(|key| (key, memmem::Finder::new(key))),
            placeholder: self.placeholder(),
            held: Vec::new(),
        }
    }

    pub(crate) fn scrub(&self, bytes: &[u8]) -> Vec<u8> {
        let mut scrubber = self.scrubber();
        let mut clean = scrubber.pass(bytes);
        clean.extend(scrubber.end());
        clean
    }
}

impl Scrubber<'_> {
    /// Gives back what surely isn't part of a key, with `tool:NAME` in place of each key.
    pub(crate) fn pass(&mut self, bytes: &[u8]) -> Vec<u8> {
        let Some((key, finder)) = &self.secret else {
            return bytes.to_vec();
        };
        self.held.extend(bytes);
        let mut clean = Vec::with_capacity(self.held.len());
        let mut from = 0;
        for at in finder.find_iter(&self.held) {
            clean.extend(&self.held[from..at]);
            clean.extend(self.placeholder.as_bytes());
            from = at + key.len();
        }
        let rest = &self.held[from..];
        let longest = rest.len().min(key.len() - 1);
        let begun = (1..=longest).rev().find(|len| rest.ends_with(&key[..*len]));
        let sure = rest.len() - begun.unwrap_or(0);
        clean.extend(&rest[..sure]);
        self.held.drain(..from + sure);
        clean
    }

    /// The last bytes, once no more come.
    pub(crate) fn end(&mut self) -> Vec<u8> {
        mem::take(&mut self.held)
    }
}

impl TryFrom<String> for Key {
    type Error = BadKey;

    /// A shorter one would be found in answers by chance.
    fn try_from(key: String) -> Result<Self, BadKey> {
        let is_plain = key.bytes().all(|byte| byte.is_ascii_graphic());
        if is_plain && (8..=4096).contains(&key.len()) {
            Ok(Self(key))
        } else {
            Err(BadKey)
        }
    }
}

impl From<Key> for String {
    fn from(key: Key) -> Self {
        key.0
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Key")
    }
}

#[cfg(test)]
mod tests {
    use colossal_core::testing::Dice;

    use super::*;

    fn tool(key: &str) -> Tool {
        Tool {
            name: "a".to_owned(),
            address: "https://api.example.com".parse().unwrap(),
            network: Network::Public,
            secret: Some(Secret {
                header: "x-key".to_owned(),
                key: Key::try_from(key.to_owned()).unwrap(),
            }),
        }
    }

    #[test]
    fn the_key_goes_only_where_the_tool_wants_it() {
        let tool = tool("sk-12345");
        for (name, value, filled) in [
            ("x-key", "tool:a", "sk-12345"),
            ("x-key", "Bearer tool:a", "Bearer sk-12345"),
            ("x-key", "tool:ab", "tool:ab"),
            ("x-key", "tool:a b", "tool:a b"),
            ("x-key", "xtool:a", "xtool:a"),
            ("x-other", "tool:a", "tool:a"),
        ] {
            assert_eq!(tool.fill(name, value), filled);
        }
        for (value, name) in [
            ("tool:a", Some("a")),
            ("Bearer tool:a b", Some("a b")),
            ("xtool:a", None),
            ("Bearer sk-12345", None),
            ("a word: tool:a", None),
        ] {
            assert_eq!(tool_of_key(value), name, "{value}");
        }
        assert!(!format!("{tool:?}").contains("sk-"));
    }

    #[test]
    fn a_key_that_would_end_a_header_or_is_short_is_refused() {
        for key in ["1234567", "12345678\r\n", "1234 5678", &"1".repeat(4097)] {
            assert_eq!(Key::try_from(key.to_owned()), Err(BadKey), "{key:?}");
        }
    }

    #[test]
    fn a_key_is_found_wherever_the_parts_of_an_answer_end() {
        let mut dice = Dice(5);
        for key in ["abababac", "aaaaaaaa", "sk-12345"] {
            let tool = tool(key);
            for _ in 0..2_000 {
                let mut answer = String::new();
                for _ in 0..dice.roll(6) {
                    answer += dice.pick(&["a", "ab", "sk-", "x", key, &key[..5]]);
                }
                let mut scrubber = tool.scrubber();
                let mut clean = Vec::new();
                let mut rest = answer.as_bytes();
                while !rest.is_empty() {
                    let most = rest.len() as u64;
                    let len = usize::try_from(1 + dice.roll(most)).unwrap();
                    clean.extend(scrubber.pass(&rest[..len]));
                    rest = &rest[len..];
                }
                clean.extend(scrubber.end());
                let clean = String::from_utf8(clean).unwrap();
                assert_eq!(clean, answer.replace(key, "tool:a"), "{answer}");
            }
        }
    }
}
