//! What a program waits for, by its kind and tag. As JSON, it is also the wait's tag in the core.

use colossal_core::Name;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Wait {
    Call(Tag),
    /// What a person says.
    Ask(Tag),
    /// The agent's next message.
    Receive(Tag),
    Timer(Tag),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Tag {
    /// The adapter's own, for a program that is there until the end. It means nothing after its turn.
    Number(u64),
    /// The program's own. Its wait outlives the turn.
    Name(String),
}

impl Wait {
    /// None if no program can have waited under this tag.
    pub fn of(tag: &Name) -> Option<Self> {
        serde_json::from_str(&tag.0).ok()
    }

    pub fn tag(&self) -> &Tag {
        match self {
            Self::Call(tag) | Self::Ask(tag) | Self::Receive(tag) | Self::Timer(tag) => tag,
        }
    }
}

impl From<&Wait> for Name {
    fn from(wait: &Wait) -> Self {
        Self(serde_json::to_string(wait).expect("a kind and a tag can be written"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_is_never_taken_for_the_name_that_looks_like_it() {
        let number = Wait::Call(Tag::Number(3));
        let name = Wait::Call(Tag::Name("3".to_owned()));
        assert_eq!(Name::from(&number), r#"{"call":3}"#.into());
        assert_eq!(Name::from(&name), r#"{"call":"3"}"#.into());
        for wait in [number, name, Wait::Timer(Tag::Name("\"é".to_owned()))] {
            assert_eq!(Wait::of(&Name::from(&wait)), Some(wait));
        }
        assert_eq!(Wait::of(&"timer".into()), None);
    }
}
