//! The keys of people and programs: `colossal_HOME_NUMBER_SECRET`.
//!
//! The first two parts say whose key it is, so nobody has to look for it. The secret is 256 random
//! bits in hexadecimal, and the log has only its hash. All keys look alike, so that programs which
//! search for leaked ones can find them: `colossal_[0-9]+_[0-9]+_[0-9a-f]{64}`.

use std::fmt::{self, Write};
use std::str::FromStr;

use colossal_core::{BoundaryId, Caller, Digest, RecordNumber};
use serde::{Deserialize, Serialize};

const PREFIX: &str = "colossal";

/// What a person has. It can't be printed by accident, only with [`Key::reveal`].
#[derive(Clone, PartialEq, Eq)]
pub struct Key {
    pub caller: Caller,
    pub secret: Secret,
}

/// 64 hexadecimal digits in small letters.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

/// Who asks, and the hash of the secret that they showed. The node compares it with the one it has.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Signature {
    pub caller: Caller,
    pub hash: Digest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("a key has the form colossal_HOME_NUMBER_SECRET")]
pub struct BadKey;

impl Key {
    pub fn signature(&self) -> Signature {
        Signature {
            caller: self.caller,
            hash: self.secret.hash(),
        }
    }

    pub fn reveal(&self) -> String {
        format!("{}{}", Self::start(self.caller), self.secret.0)
    }

    /// All but the secret, for someone who drew that themself.
    pub fn start(caller: Caller) -> String {
        format!("{PREFIX}_{}_{}_", caller.home, caller.number.0)
    }
}

impl Secret {
    /// Fails only if the system has no random numbers.
    pub fn draw() -> Result<Self, getrandom::Error> {
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes)?;
        let mut digits = String::with_capacity(64);
        for byte in bytes {
            write!(digits, "{byte:02x}").expect("a String takes everything");
        }
        Ok(Self(digits))
    }

    /// The hash of the 64 digits, so that anyone can work it out with the tools of their system.
    pub fn hash(&self) -> Digest {
        Digest::of(self.0.as_bytes())
    }

    pub fn reveal(&self) -> &str {
        &self.0
    }
}

impl FromStr for Key {
    type Err = BadKey;

    fn from_str(text: &str) -> Result<Self, BadKey> {
        let mut parts = text.split('_');
        let mut next = || parts.next().ok_or(BadKey);
        if next()? != PREFIX {
            return Err(BadKey);
        }
        let caller = Caller {
            home: BoundaryId(number(next()?)?),
            number: RecordNumber(number(next()?)?),
        };
        let secret = next()?.parse()?;
        match parts.next() {
            None => Ok(Self { caller, secret }),
            Some(_) => Err(BadKey),
        }
    }
}

impl FromStr for Secret {
    type Err = BadKey;

    fn from_str(text: &str) -> Result<Self, BadKey> {
        let is_digit = |byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
        if text.len() == 64 && text.bytes().all(is_digit) {
            Ok(Self(text.to_owned()))
        } else {
            Err(BadKey)
        }
    }
}

/// In the one way to write it.
fn number(text: &str) -> Result<u64, BadKey> {
    let number: u64 = text.parse().map_err(|_| BadKey)?;
    (number.to_string() == text).then_some(number).ok_or(BadKey)
}

impl fmt::Debug for Key {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}...", Self::start(self.caller))
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Secret")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_reads_the_same_after_it_was_written() {
        let caller = Caller {
            home: BoundaryId(2048),
            number: RecordNumber(17),
        };
        let secret = Secret::draw().unwrap();
        let key = Key { caller, secret };
        let text = key.reveal();
        assert_eq!(text.len(), "colossal_2048_17_".len() + 64);
        assert_eq!(text.parse::<Key>().as_ref(), Ok(&key));
        assert_eq!(key.signature().hash, Digest::of(&text.as_bytes()[17..]));
        assert_ne!(Secret::draw().unwrap(), key.secret);
    }

    #[test]
    fn nothing_else_is_a_key() {
        let secret = "0123456789abcdef".repeat(4);
        assert!(format!("colossal_0_0_{secret}").parse::<Key>().is_ok());
        for text in [
            String::new(),
            secret.clone(),
            format!("colossal_0_{secret}"),
            format!("other_0_0_{secret}"),
            format!("colossal_0_0_{secret}_"),
            format!("colossal_+0_0_{secret}"),
            format!("colossal_00_0_{secret}"),
            format!("colossal_0_-1_{secret}"),
            format!("colossal_0_99999999999999999999_{secret}"),
            format!("colossal_0_0_{}", &secret[1..]),
            format!("colossal_0_0_{}", secret.to_uppercase()),
        ] {
            assert_eq!(text.parse::<Key>(), Err(BadKey), "{text}");
        }
    }

    #[test]
    fn a_key_is_not_printed_by_accident() {
        let caller = Caller::FIRST;
        let secret = Secret::draw().unwrap();
        let printed = format!(
            "{:?} {secret:?}",
            Key {
                caller,
                secret: secret.clone()
            }
        );
        assert!(!printed.contains(&secret.reveal()[..8]), "{printed}");
    }
}
