//! Money, limits and hashes, as people write them.

use std::fmt;
use std::num::NonZeroU64;

use colossal_core::{Digest, Money};
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Dollars as a decimal number in a text, such as `"12.50"`, so that no program rounds them. A plain
/// number is read as well.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Dollars(pub u64);

const DOLLAR: u64 = 1_000_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("money is written in dollars with at most nine decimals, such as \"12.50\"")]
pub struct BadDollars;

/// Of a boundary or an agent, for itself and all that is inside. What is missing has no limit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub day: Option<Dollars>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub month: Option<Dollars>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub all: Option<Dollars>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agents: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    /// A second.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<NonZeroU64>,
}

/// A SHA-256 in 64 hexadecimal digits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Hash(pub Digest);

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("a hash is a SHA-256 in 64 hexadecimal digits")]
pub struct BadHash;

impl From<Money> for Dollars {
    fn from(money: Money) -> Self {
        Self(money.0)
    }
}

impl From<Dollars> for Money {
    fn from(dollars: Dollars) -> Self {
        Self(dollars.0)
    }
}

impl From<Limits> for colossal_core::Limits {
    fn from(limits: Limits) -> Self {
        let money = |limit: Option<Dollars>| limit.map_or(Money::MAX, Money::from);
        Self {
            day: money(limits.day),
            month: money(limits.month),
            all: money(limits.all),
            agents: limits.agents.unwrap_or(u64::MAX),
            bytes: limits.bytes.unwrap_or(u64::MAX),
            steps: limits.steps.unwrap_or(NonZeroU64::MAX),
        }
    }
}

impl From<colossal_core::Limits> for Limits {
    fn from(limits: colossal_core::Limits) -> Self {
        let money = |limit: Money| (limit != Money::MAX).then_some(limit.into());
        let number = |limit: u64| (limit != u64::MAX).then_some(limit);
        Self {
            day: money(limits.day),
            month: money(limits.month),
            all: money(limits.all),
            agents: number(limits.agents),
            bytes: number(limits.bytes),
            steps: (limits.steps != NonZeroU64::MAX).then_some(limits.steps),
        }
    }
}

impl TryFrom<String> for Hash {
    type Error = BadHash;

    fn try_from(text: String) -> Result<Self, BadHash> {
        let mut hash = [0; 32];
        if text.len() != 64 || !text.bytes().all(|digit| digit.is_ascii_hexdigit()) {
            return Err(BadHash);
        }
        for (index, byte) in hash.iter_mut().enumerate() {
            let digits = &text[2 * index..2 * index + 2];
            *byte = u8::from_str_radix(digits, 16).map_err(|_| BadHash)?;
        }
        Ok(Self(Digest(hash)))
    }
}

impl From<Hash> for String {
    fn from(Hash(Digest(bytes)): Hash) -> Self {
        let digit = |half: u8| char::from_digit(half.into(), 16).expect("half a byte is a digit");
        bytes
            .iter()
            .flat_map(|byte| [digit(byte >> 4), digit(byte & 15)])
            .collect()
    }
}

impl fmt::Display for Dollars {
    /// With the cents, and as many more digits as it takes.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let digits = format!("{:09}", self.0 % DOLLAR);
        let (cents, rest) = digits.split_at(2);
        let rest = rest.trim_end_matches('0');
        write!(formatter, "{}.{cents}{rest}", self.0 / DOLLAR)
    }
}

impl std::str::FromStr for Dollars {
    type Err = BadDollars;

    fn from_str(text: &str) -> Result<Self, BadDollars> {
        let (whole, decimals) = text.split_once('.').unwrap_or((text, "0"));
        let is_number =
            |digits: &str| !digits.is_empty() && digits.bytes().all(|digit| digit.is_ascii_digit());
        if !is_number(whole) || !is_number(decimals) || decimals.len() > 9 {
            return Err(BadDollars);
        }
        let whole: u64 = whole.parse().map_err(|_| BadDollars)?;
        let decimals: u64 = format!("{decimals:0<9}").parse().map_err(|_| BadDollars)?;
        let sum = whole
            .checked_mul(DOLLAR)
            .and_then(|sum| sum.checked_add(decimals));
        sum.map(Self).ok_or(BadDollars)
    }
}

impl Serialize for Dollars {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Dollars {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(DollarsVisitor)
    }
}

struct DollarsVisitor;

impl Visitor<'_> for DollarsVisitor {
    type Value = Dollars;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("dollars, such as \"12.50\"")
    }

    fn visit_str<E: de::Error>(self, text: &str) -> Result<Dollars, E> {
        text.parse().map_err(E::custom)
    }

    fn visit_u64<E: de::Error>(self, whole: u64) -> Result<Dollars, E> {
        self.visit_str(&whole.to_string())
    }

    /// The shortest number that means the same is the one that was written.
    fn visit_f64<E: de::Error>(self, number: f64) -> Result<Dollars, E> {
        self.visit_str(&number.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hash_reads_back_and_nothing_else_is_one() {
        let hash = Hash(Digest(std::array::from_fn(|index| {
            7 * u8::try_from(index).unwrap()
        })));
        let text = String::from(hash);
        assert!(text.starts_with("00070e15"), "{text}");
        assert_eq!(Hash::try_from(text.clone()), Ok(hash));
        assert_eq!(Hash::try_from(text.to_uppercase()), Ok(hash));
        for wrong in ["", &text[1..], &text.replace('7', "x"), &"é".repeat(32)] {
            assert_eq!(Hash::try_from(wrong.to_owned()), Err(BadHash), "{wrong}");
        }
    }

    #[test]
    fn dollars_read_the_same_after_they_were_written() {
        for (text, money) in [
            ("0.00", 0),
            ("12.50", 12_500_000_000),
            ("0.000000001", 1),
            ("0.10", 100_000_000),
            ("18446744073.709551615", u64::MAX),
        ] {
            assert_eq!(text.parse(), Ok(Dollars(money)));
            assert_eq!(Dollars(money).to_string(), text);
        }
        for text in [
            "",
            ".",
            "1.",
            ".5",
            "-1",
            "+1",
            "1e3",
            "1.0000000001",
            "18446744074",
            "1,5",
        ] {
            assert_eq!(text.parse::<Dollars>(), Err(BadDollars), "{text}");
        }
    }

    #[test]
    fn a_plain_number_is_money_too() {
        for (json, money) in [
            ("5", 5 * DOLLAR),
            ("0.1", DOLLAR / 10),
            ("\"0.1\"", DOLLAR / 10),
        ] {
            assert_eq!(
                serde_json::from_str::<Dollars>(json).unwrap(),
                Dollars(money)
            );
        }
        for json in ["-5", "1e30", "true", "null"] {
            assert!(serde_json::from_str::<Dollars>(json).is_err(), "{json}");
        }
    }

    #[test]
    fn a_limit_that_is_missing_is_none() {
        let limits: Limits = serde_json::from_str(r#"{"day": "5.00", "agents": 10}"#).unwrap();
        let core = colossal_core::Limits::from(limits);
        assert_eq!((core.day, core.month), (Money(5 * DOLLAR), Money::MAX));
        assert_eq!((core.agents, core.bytes), (10, u64::MAX));
        assert_eq!(Limits::from(core), limits);
        assert_eq!(
            serde_json::to_string(&limits).unwrap(),
            r#"{"day":"5.00","agents":10}"#
        );
        assert!(serde_json::from_str::<Limits>(r#"{"dya": "5.00"}"#).is_err());
    }
}
