//! What agents and people say to each other, which is JSON.

use std::fmt;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use serde_json::value::{RawValue, to_raw_value};

/// JSON as its author wrote it, line breaks between its parts included.
#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Said(Box<RawValue>);

impl Said {
    /// What an agent said or keeps. Bytes that are no JSON are a string, as they are to the agent.
    ///
    /// JavaScript can cut a text in the middle of a character, and writes the half as an escape that
    /// many readers refuse, with all that stands around it. So it becomes `�`.
    pub fn of(bytes: &[u8]) -> Self {
        let Ok(said) = serde_json::from_slice::<Self>(bytes) else {
            return Self::text(&super::text(bytes));
        };
        let json = said.as_json();
        if !json.contains(r"\ud") && !json.contains(r"\uD") {
            return said;
        }
        let whole = RawValue::from_string(without_halves(json));
        Self(whole.expect("one escape in place of another is JSON, too"))
    }

    pub fn text(text: &str) -> Self {
        Self(to_raw_value(text).expect("a string can be written"))
    }

    pub fn as_json(&self) -> &str {
        self.0.get()
    }

    /// For people: a string as it reads, and anything else as it is written.
    pub fn to_text(&self) -> String {
        serde_json::from_str(self.as_json()).unwrap_or_else(|_| self.as_json().to_owned())
    }

    /// Reads one from an object that serde has taken apart already, as it does for a tagged enum. The
    /// value is the same then, but not each byte.
    pub(super) fn from_parts<'de, D: Deserializer<'de>>(parts: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(parts)?;
        to_raw_value(&value).map(Self).map_err(D::Error::custom)
    }
}

/// Half of a character outside of the first 65,536, which JSON writes as an escape for each half.
#[derive(PartialEq, Eq)]
enum Half {
    First,
    Second,
}

impl Half {
    /// The one with which this text begins.
    fn at(text: &str) -> Option<Self> {
        let digits = text.strip_prefix(r"\u")?.get(..4)?;
        match u16::from_str_radix(digits, 16).ok()? {
            0xd800..=0xdbff => Some(Self::First),
            0xdc00..=0xdfff => Some(Self::Second),
            _ => None,
        }
    }
}

fn without_halves(json: &str) -> String {
    let mut whole = String::with_capacity(json.len());
    let mut rest = json;
    // Only escapes have one, in all of JSON.
    while let Some(at) = rest.find('\\') {
        let (before, escape) = rest.split_at(at);
        whole.push_str(before);
        let (written, after) = match Half::at(escape) {
            None => escape.split_at(2),
            Some(Half::First) if Half::at(&escape[6..]) == Some(Half::Second) => {
                escape.split_at(12)
            }
            Some(Half::First | Half::Second) => (r"\ufffd", &escape[6..]),
        };
        whole.push_str(written);
        rest = after;
    }
    whole + rest
}

impl From<Said> for String {
    fn from(Said(json): Said) -> Self {
        Box::<str>::from(json).into()
    }
}

impl PartialEq for Said {
    fn eq(&self, other: &Self) -> bool {
        self.as_json() == other.as_json()
    }
}

impl Eq for Said {}

impl fmt::Debug for Said {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_json())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_said_keeps_every_byte() {
        let deep = format!("{}{}", "[".repeat(1_000), "]".repeat(1_000));
        for json in [
            r#""42""#,
            "42",
            "0.12345678901234567",
            "123456789012345678901234567890",
            r#"{"b": 1, "a": [null, true]}"#,
            "{\n  \"b\": 1\r\n}",
            r#""\ud83e\udd8f \\ud83e""#,
            &deep,
        ] {
            let said = Said::of(json.as_bytes());
            assert_eq!(said.as_json(), json);
            assert_eq!(serde_json::to_string(&said).unwrap(), json);
            assert_eq!(String::from(said), json);
        }
    }

    #[test]
    fn half_a_character_is_shown_as_one_that_is_missing() {
        for (json, right) in [
            (r#""\ud83e""#, r#""\ufffd""#),
            (r#"["\uD83E\n\udd8f"]"#, r#"["\ufffd\n\ufffd"]"#),
            (r#""\ud83e\ud83e\udd8f\\""#, r#""\ufffd\ud83e\udd8f\\""#),
            (r#""\\\ud83e\\ud83e""#, r#""\\\ufffd\\ud83e""#),
        ] {
            assert_eq!(Said::of(json.as_bytes()).as_json(), right);
            serde_json::from_str::<Value>(right).unwrap();
        }
    }

    #[test]
    fn people_read_a_string_without_its_quotes() {
        for (json, right) in [
            (r#""It left on \"Monday\".""#, r#"It left on "Monday"."#),
            (r#"{"table": 4}"#, r#"{"table": 4}"#),
            ("42", "42"),
        ] {
            assert_eq!(Said::of(json.as_bytes()).to_text(), right);
        }
    }

    #[test]
    fn bytes_that_are_no_json_are_a_string() {
        for (bytes, right) in [
            (&b""[..], r#""""#),
            (b"It left on Monday.", r#""It left on Monday.""#),
            (b"{\"table\": ", r#""{\"table\": ""#),
            (b"a\xffb", "\"a\u{fffd}b\""),
        ] {
            assert_eq!(Said::of(bytes).as_json(), right);
        }
    }
}
