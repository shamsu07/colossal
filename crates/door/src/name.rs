//! How places, requests and calls are named in addresses and answers.

use std::fmt::{self, Write};
use std::str::{self, FromStr};

use colossal_core::{
    AgentId, AgentRef, Attempt, CallName, EffectId, Name, RecordNumber, RequestId, StepNumber,
    Time, TurnNumber,
};
use serde::{Deserialize, Serialize};

/// The way to a boundary or an agent, from the boundary in which someone is at home. That one is the
/// empty path.
///
/// It is written `support/eu/@anna/@helper`: an agent has an `@` before its name, since an agent and
/// a boundary beside it may have the same. In a name `/`, `%` and an `@` at its start are written as
/// in web addresses: `%2F`, `%25`, `%40`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Path(pub Vec<Part>);

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Part {
    Boundary(Name),
    Agent(Name),
}

/// A request's name for its caller: a UUID of version 7, which says when it was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RequestName(u128);

/// A call or a question, in the form in which people hand it back. The number is that of a call's
/// attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CallId(pub Attempt);

/// What is wrong with a name, in words for whoever wrote it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BadName {
    #[error("a part of the path has no name, or a % without two digits after it")]
    Path,
    #[error("a request is named by a UUID of version 7")]
    Request,
    #[error("no such call")]
    Call,
}

impl Path {
    /// The path of something that is directly inside.
    #[must_use]
    pub fn with(&self, part: Part) -> Self {
        let mut parts = self.0.clone();
        parts.push(part);
        Self(parts)
    }

    pub fn is_home(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Display for Path {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, part) in self.0.iter().enumerate() {
            if index > 0 {
                formatter.write_char('/')?;
            }
            part.fmt(formatter)?;
        }
        Ok(())
    }
}

impl fmt::Display for Part {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Boundary(name) => name,
            Self::Agent(name) => {
                formatter.write_char('@')?;
                name
            }
        };
        for (index, character) in name.0.chars().enumerate() {
            match character {
                '/' => formatter.write_str("%2F")?,
                '%' => formatter.write_str("%25")?,
                '@' if index == 0 => formatter.write_str("%40")?,
                other => formatter.write_char(other)?,
            }
        }
        Ok(())
    }
}

impl FromStr for Path {
    type Err = BadName;

    fn from_str(text: &str) -> Result<Self, BadName> {
        if text.is_empty() {
            return Ok(Self::default());
        }
        text.split('/')
            .map(str::parse)
            .collect::<Result<_, _>>()
            .map(Self)
    }
}

impl FromStr for Part {
    type Err = BadName;

    fn from_str(text: &str) -> Result<Self, BadName> {
        let (kind, name): (fn(Name) -> Self, _) = match text.strip_prefix('@') {
            Some(name) => (Self::Agent, name),
            None => (Self::Boundary, text),
        };
        let name = decode(name).filter(|name| !name.is_empty());
        name.map(|name| kind(Name(name))).ok_or(BadName::Path)
    }
}

/// Turns `%2F` and its like into what they stand for. None if that is no text.
pub(crate) fn decode(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        rest = after;
        if byte != b'%' {
            bytes.push(byte);
            continue;
        }
        let (digits, after) = rest.split_at_checked(2)?;
        if !digits.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        bytes.push(u8::from_str_radix(str::from_utf8(digits).ok()?, 16).ok()?);
        rest = after;
    }
    String::from_utf8(bytes).ok()
}

impl RequestName {
    /// A new one, from the time and 64 random bits.
    pub fn new(now: Time, random: u64) -> Self {
        let time = u128::from(now.0) << 80;
        let (high, low) = (random >> 62, random & (u64::MAX >> 2));
        Self(time | 7 << 76 | u128::from(high) << 64 | 2 << 62 | u128::from(low))
    }

    /// What the core knows it by: the time, and the last 64 of the 74 random bits. A program that
    /// counts in some of the bits does so in the last ones.
    pub fn id(self) -> RequestId {
        let bits = self.0;
        let part = |shift: u32, mask: u64| {
            u64::try_from(bits >> shift & u128::from(mask)).expect("the mask leaves 64 bits")
        };
        RequestId {
            made: Time(part(80, u64::MAX >> 16)),
            nonce: part(64, 3) << 62 | part(0, u64::MAX >> 2),
        }
    }
}

impl fmt::Display for RequestName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let digits = format!("{:032x}", self.0);
        let parts = [
            &digits[..8],
            &digits[8..12],
            &digits[12..16],
            &digits[16..20],
            &digits[20..],
        ];
        formatter.write_str(&parts.join("-"))
    }
}

impl FromStr for RequestName {
    type Err = BadName;

    fn from_str(text: &str) -> Result<Self, BadName> {
        let hyphens = [8, 13, 18, 23];
        let is_formed = text.len() == 36
            && text.bytes().enumerate().all(|(index, byte)| {
                if hyphens.contains(&index) {
                    byte == b'-'
                } else {
                    byte.is_ascii_hexdigit()
                }
            });
        if !is_formed {
            return Err(BadName::Request);
        }
        let digits = text.replace('-', "");
        let bits = u128::from_str_radix(&digits, 16).map_err(|_| BadName::Request)?;
        let is_seven = bits >> 76 & 0xf == 7 && bits >> 62 & 3 == 2;
        is_seven.then_some(Self(bits)).ok_or(BadName::Request)
    }
}

impl fmt::Display for CallId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Attempt {
            call: CallName { agent, effect },
            number,
        } = self.0;
        write!(
            formatter,
            "{:x}-{}-{}-{}-{}-{number}",
            agent.id.0, agent.birth.0, effect.turn.0, effect.step.0, effect.place
        )
    }
}

impl FromStr for CallId {
    type Err = BadName;

    fn from_str(text: &str) -> Result<Self, BadName> {
        let mut parts = text.split('-');
        let mut next = || parts.next().ok_or(BadName::Call);
        let bad = |_| BadName::Call;
        let id = u128::from_str_radix(next()?, 16).map_err(bad)?;
        let birth = next()?.parse().map_err(bad)?;
        let turn = next()?.parse().map_err(bad)?;
        let step = next()?.parse().map_err(bad)?;
        let place = next()?.parse().map_err(bad)?;
        let number = next()?.parse().map_err(bad)?;
        let agent = AgentRef {
            id: AgentId(id),
            birth: RecordNumber(birth),
        };
        let effect = EffectId {
            turn: TurnNumber(turn),
            step: StepNumber(step),
            place,
        };
        let id = Self(Attempt {
            call: CallName { agent, effect },
            number,
        });
        // There is one way to write it.
        (id.to_string() == text).then_some(id).ok_or(BadName::Call)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_reads_the_same_after_it_was_written() {
        let path = Path(vec![
            Part::Boundary("support/eu".into()),
            Part::Boundary("@home 100%".into()),
            Part::Agent("@anna".into()),
            Part::Agent("größe".into()),
        ]);
        let text = "support%2Feu/%40home 100%25/@%40anna/@größe";
        assert_eq!(path.to_string(), text);
        assert_eq!(text.parse(), Ok(path));
        assert_eq!("".parse(), Ok(Path::default()));
        assert_eq!(
            "a%C3%A9".parse(),
            Ok(Path(vec![Part::Boundary("aé".into())]))
        );
        for text in [
            "/", "a/", "/a", "a//b", "@", "a%", "a%2", "a%+1", "a%zz", "%ff",
        ] {
            assert_eq!(text.parse::<Path>(), Err(BadName::Path), "{text}");
        }
    }

    #[test]
    fn a_request_is_named_by_its_time_and_random_bits() {
        let now = Time(1_798_329_540_000);
        for random in [0, 1, u64::MAX, 0xc123_4567_89ab_cdef] {
            let name = RequestName::new(now, random);
            assert_eq!(
                name.id(),
                RequestId {
                    made: now,
                    nonce: random
                }
            );
            assert_eq!(name.to_string().parse(), Ok(name));
        }
        // The example of RFC 9562.
        let name: RequestName = "017F22E2-79B0-7CC3-98C4-DC0C0C07398F".parse().unwrap();
        assert_eq!(name.id().made, Time(1_645_557_742_000));
        assert_eq!(name.to_string(), "017f22e2-79b0-7cc3-98c4-dc0c0c07398f");
        for text in [
            "",
            "017f22e279b07cc398c4dc0c0c07398f",
            "017f22e2-79b0-4cc3-98c4-dc0c0c07398f",
            "017f22e2-79b0-7cc3-58c4-dc0c0c07398f",
            "017f22e2-79b0-7cc3-98c4-dc0c0c07398g",
            "+17f22e2-79b0-7cc3-98c4-dc0c0c07398f",
            "017f22e2-79b0-7cc3-98c4-dc0c0c07398é",
        ] {
            assert_eq!(text.parse::<RequestName>(), Err(BadName::Request), "{text}");
        }
    }

    #[test]
    fn a_call_reads_the_same_after_it_was_written() {
        let text = "a00000001-7-3-2-1-4";
        let id: CallId = text.parse().unwrap();
        assert_eq!(id.0.call.agent.id, AgentId(0xa_0000_0001));
        assert_eq!((id.0.call.effect.place, id.0.number), (1, 4));
        assert_eq!(id.to_string(), text);
        for text in [
            "",
            "a-7-3-2-1",
            "a-7-3-2-1-4-",
            "a-7-3-2-+1-4",
            "A-7-3-2-1-4",
        ] {
            assert_eq!(text.parse::<CallId>(), Err(BadName::Call), "{text}");
        }
    }
}
