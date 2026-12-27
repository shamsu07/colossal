//! What a step came to, as the engine writes it (`engine/README.md`), in the words of the core.

use std::fmt;
use std::marker::PhantomData;

use colossal_core::{Digest, Effect, Less, Name, Sending, Time, limits};
use serde::Deserialize;
use serde::de::{Deserializer, IgnoredAny, SeqAccess, Visitor};
use serde_json::value::RawValue;

use crate::turn::digest;
use crate::wait::{Tag, Wait};

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub status: Status,
    /// In the order in which the code asked. If it asked for more than a step may, there is one too
    /// many here, so that the core sees it and refuses the step.
    pub asked: Vec<Asked>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Open,
    /// With what the code returned, as JSON. Nothing is `null`.
    Done(String),
    /// The code threw this error.
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked {
    Effect(Effect),
    /// Becomes an [`Effect::Call`] with the terms of the tool that covers its address.
    Call {
        tag: Name,
        request: Request,
        less: Less,
    },
    /// A message to the agent with this id, or to the helper with this name.
    Send {
        to: String,
        text: Vec<u8>,
    },
    Make(Helper),
    /// Ends the helper with this name, or the agent itself.
    End {
        name: Option<String>,
    },
}

/// A request over HTTP.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub content: Content,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Content {
    Text(String),
    /// Bytes that are no text.
    Base64(String),
}

/// An agent to be made.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Helper {
    pub name: String,
    /// None is the one that its maker runs.
    pub program: Option<String>,
    /// The boundary that its maker has made for it.
    pub within: Option<String>,
    /// Its first message.
    #[serde(rename = "message", deserialize_with = "json")]
    pub text: Vec<u8>,
}

/// What a step came to, with the parts of a `colossal_core::Step` that follow from it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ran {
    /// How many of its events it was given. The others came after its turn had ended.
    pub events: u32,
    pub digest: Digest,
    /// Of all those events together.
    pub outcome: Outcome,
}

/// An outcome as it is written.
#[derive(Deserialize)]
struct Written<'a> {
    status: WrittenStatus,
    #[serde(borrow, default)]
    result: Option<&'a RawValue>,
    #[serde(default)]
    reason: String,
    #[serde(borrow, deserialize_with = "one_too_many")]
    effects: Vec<WrittenEffect<'a>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum WrittenStatus {
    Open,
    Done,
    Failed,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum WrittenEffect<'a> {
    Call(WrittenCall),
    Ask {
        tag: Tag,
        #[serde(borrow)]
        question: &'a RawValue,
        room: u64,
        deadline: u64,
    },
    Receive {
        tag: Tag,
        deadline: u64,
    },
    Timer {
        tag: Tag,
        at: u64,
    },
    Cancel(Wait),
    Send {
        to: String,
        #[serde(borrow)]
        message: &'a RawValue,
    },
    Make(Helper),
    End {
        name: Option<String>,
    },
    Set {
        name: String,
        #[serde(borrow)]
        value: &'a RawValue,
    },
    Delete {
        name: String,
    },
    Append {
        name: String,
        #[serde(borrow, deserialize_with = "one_too_many")]
        items: Vec<&'a RawValue>,
    },
    Cut {
        name: String,
        count: u64,
    },
}

#[derive(Deserialize)]
struct WrittenCall {
    tag: Tag,
    method: String,
    url: String,
    #[serde(deserialize_with = "one_too_many")]
    headers: Vec<(String, String)>,
    #[serde(default)]
    body: String,
    bytes: Option<String>,
    sending: Option<WrittenSending>,
    room: Option<u64>,
    deadline: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum WrittenSending {
    Once,
    Keyed,
    Repeat,
}

impl Ran {
    /// Takes what each event came to, up to the one that ended the turn.
    pub(crate) fn parse(texts: &[String]) -> serde_json::Result<Self> {
        let mut outcome = Outcome {
            status: Status::Open,
            asked: Vec::new(),
        };
        let mut events = 0;
        for text in texts {
            let Outcome { status, asked } = Outcome::parse(text)?;
            outcome.status = status;
            outcome.asked.extend(asked);
            outcome.asked.truncate(limits::EFFECTS_IN_STEP + 1);
            events += 1;
            if outcome.status != Status::Open {
                break;
            }
        }
        Ok(Self {
            events: u32::try_from(events).expect("a step has few events"),
            digest: digest(&texts[..events]),
            outcome,
        })
    }
}

impl Outcome {
    fn parse(text: &str) -> serde_json::Result<Self> {
        let written: Written<'_> = serde_json::from_str(text)?;
        let status = match written.status {
            WrittenStatus::Open => Status::Open,
            WrittenStatus::Done => {
                let result = written.result.map_or("null", RawValue::get);
                Status::Done(result.to_owned())
            }
            WrittenStatus::Failed => Status::Failed(written.reason),
        };
        let mut asked = Vec::new();
        for effect in written.effects {
            effect.add_to(&mut asked);
            if asked.len() > limits::EFFECTS_IN_STEP {
                asked.truncate(limits::EFFECTS_IN_STEP + 1);
                break;
            }
        }
        Ok(Self { status, asked })
    }
}

impl WrittenEffect<'_> {
    fn add_to(self, asked: &mut Vec<Asked>) {
        let effect = match self {
            Self::Call(call) => return asked.push(call.into()),
            Self::Send { to, message } => {
                let text = message.get().into();
                return asked.push(Asked::Send { to, text });
            }
            Self::Make(helper) => return asked.push(Asked::Make(helper)),
            Self::End { name } => return asked.push(Asked::End { name }),
            Self::Append { name, items } => {
                let list = Name(name);
                return asked.extend(items.into_iter().map(|item| {
                    let (list, item) = (list.clone(), item.get().into());
                    Asked::Effect(Effect::Append { list, item })
                }));
            }
            Self::Ask {
                tag,
                question,
                room,
                deadline,
            } => Effect::Ask {
                tag: Name::from(&Wait::Ask(tag)),
                deadline: Time(deadline),
                question: question.get().into(),
                room,
            },
            Self::Receive { tag, deadline } => Effect::Receive {
                tag: Name::from(&Wait::Receive(tag)),
                deadline: Time(deadline),
            },
            Self::Timer { tag, at } => Effect::Timer {
                tag: Name::from(&Wait::Timer(tag)),
                at: Time(at),
            },
            Self::Cancel(wait) => Effect::Cancel {
                tag: Name::from(&wait),
            },
            Self::Set { name, value } => Effect::Set {
                name: Name(name),
                value: value.get().into(),
            },
            Self::Delete { name } => Effect::Delete { name: Name(name) },
            Self::Cut { name, count } => Effect::Cut {
                list: Name(name),
                items: count,
            },
        };
        asked.push(Asked::Effect(effect));
    }
}

impl From<WrittenCall> for Asked {
    fn from(call: WrittenCall) -> Self {
        let sending = call.sending.map(|sending| match sending {
            WrittenSending::Once => Sending::Once,
            WrittenSending::Keyed => Sending::Keyed,
            WrittenSending::Repeat => Sending::Repeat,
        });
        Self::Call {
            tag: Name::from(&Wait::Call(call.tag)),
            request: Request {
                method: call.method,
                url: call.url,
                headers: call.headers,
                content: call.bytes.map_or(Content::Text(call.body), Content::Base64),
            },
            less: Less {
                sending,
                worst: None,
                room: call.room,
                deadline: call.deadline.map(Time),
            },
        }
    }
}

/// Keeps JSON as it is written.
fn json<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
    let json = <&RawValue>::deserialize(deserializer)?;
    Ok(json.get().into())
}

/// Reads a list, but keeps at most one item more than a step may have effects. A worker could
/// otherwise make the node hold many times the bytes that it sent.
fn one_too_many<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Items<T>(PhantomData<T>);

    impl<'de, T: Deserialize<'de>> Visitor<'de> for Items<T> {
        type Value = Vec<T>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a list")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut list: A) -> Result<Vec<T>, A::Error> {
            let mut items = Vec::new();
            while items.len() <= limits::EFFECTS_IN_STEP
                && let Some(item) = list.next_element()?
            {
                items.push(item);
            }
            while list.next_element::<IgnoredAny>()?.is_some() {}
            Ok(items)
        }
    }

    deserializer.deserialize_seq(Items(PhantomData))
}
