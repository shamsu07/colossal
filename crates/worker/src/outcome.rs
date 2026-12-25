//! What a step came to, as the engine writes it (`engine/README.md`), in the words of the core.

use std::fmt;
use std::marker::PhantomData;

use colossal_core::{Digest, Effect, Name, Time, limits};
use serde::Deserialize;
use serde::de::{Deserializer, IgnoredAny, SeqAccess, Visitor};
use serde_json::value::RawValue;

use crate::turn::digest;

/// A program has one timer, so all of them go by the same tag.
const TIMER: &str = "timer";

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
    /// With what the code returned, as JSON.
    Done(Option<String>),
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
    },
}

/// A request over HTTP.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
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
    Call {
        tag: u64,
        method: String,
        url: String,
        #[serde(deserialize_with = "one_too_many")]
        headers: Vec<(String, String)>,
        #[serde(default)]
        body: String,
    },
    Cancel {
        tag: u64,
    },
    Timer {
        at: Option<u64>,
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
            WrittenStatus::Done => Status::Done(written.result.map(|json| json.get().to_owned())),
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
            Self::Call {
                tag,
                method,
                url,
                headers,
                body,
            } => {
                let tag = Name(tag.to_string());
                let request = Request {
                    method,
                    url,
                    headers,
                    body,
                };
                asked.push(Asked::Call { tag, request });
                return;
            }
            Self::Append { name, items } => {
                asked.extend(items.into_iter().map(|item| {
                    Asked::Effect(Effect::Append {
                        list: Name(name.clone()),
                        item: item.get().into(),
                    })
                }));
                return;
            }
            Self::Timer { at } => {
                // The core would let the last one ring as well. To cancel none is allowed.
                asked.push(Asked::Effect(Effect::Cancel { tag: TIMER.into() }));
                let Some(at) = at else { return };
                Effect::Timer {
                    tag: TIMER.into(),
                    at: Time(at),
                }
            }
            Self::Cancel { tag } => Effect::Cancel {
                tag: Name(tag.to_string()),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(effects: &str) -> Vec<Asked> {
        let text = format!(r#"{{"status":"open","effects":[{effects}]}}"#);
        Outcome::parse(&text).unwrap().asked
    }

    #[test]
    fn an_outcome_says_how_the_turn_stands() {
        let status = |text| Outcome::parse(text).unwrap().status;
        assert_eq!(status(r#"{"status":"open","effects":[]}"#), Status::Open);
        assert_eq!(
            status(r#"{"status":"done","result":{"a": 1},"effects":[],"shown":{"left":{}}}"#),
            Status::Done(Some(r#"{"a": 1}"#.to_owned()))
        );
        assert_eq!(
            status(r#"{"status":"failed","reason":"no","effects":[]}"#),
            Status::Failed("no".to_owned())
        );
    }

    #[test]
    fn effects_become_those_of_the_core_in_their_order() {
        let list = Name::from("l");
        let effects = [
            Effect::Set {
                name: "v".into(),
                value: br#"{"x":[1]}"#.to_vec(),
            },
            Effect::Append {
                list: list.clone(),
                item: b"1".to_vec(),
            },
            Effect::Append {
                list: list.clone(),
                item: br#""b""#.to_vec(),
            },
            Effect::Cut { list, items: 3 },
            Effect::Delete { name: "v".into() },
            Effect::Cancel { tag: "4".into() },
        ];
        let written = r#"{"set":{"name":"v","value":{"x":[1]}}},
            {"append":{"name":"l","items":[1,"b"]}},{"cut":{"name":"l","count":3}},
            {"delete":{"name":"v"}},{"cancel":{"tag":4}}"#;
        assert_eq!(asked(written), effects.map(Asked::Effect));
    }

    #[test]
    fn a_new_timer_takes_the_place_of_the_last() {
        let cancel = Asked::Effect(Effect::Cancel {
            tag: "timer".into(),
        });
        let timer = Asked::Effect(Effect::Timer {
            tag: "timer".into(),
            at: Time(5),
        });
        assert_eq!(asked(r#"{"timer":{"at":5}}"#), [cancel.clone(), timer]);
        assert_eq!(asked(r#"{"timer":{"at":null}}"#), [cancel]);
    }

    #[test]
    fn a_call_keeps_what_its_tool_is_found_by() {
        let written = r#"{"call":{"tag":1,"method":"POST","url":"https://a.b/c","headers":[["x","y"]],"body":"z"}}"#;
        let request = Request {
            method: "POST".to_owned(),
            url: "https://a.b/c".to_owned(),
            headers: vec![("x".to_owned(), "y".to_owned())],
            body: "z".to_owned(),
        };
        let tag = "1".into();
        assert_eq!(asked(written), [Asked::Call { tag, request }]);
    }

    #[test]
    fn the_events_of_a_step_share_the_limit_on_effects() {
        let delete = r#"{"delete":{"name":"a"}}"#;
        let effects = vec![delete; limits::EFFECTS_IN_STEP].join(",");
        let event = format!(r#"{{"status":"open","effects":[{effects}]}}"#);
        let ran = Ran::parse(&[event.clone(), event]).unwrap();
        assert_eq!(ran.outcome.asked.len(), limits::EFFECTS_IN_STEP + 1);
    }

    #[test]
    fn too_many_effects_are_seen_but_not_kept() {
        let most = limits::EFFECTS_IN_STEP;
        let cancels = |count| vec![r#"{"cancel":{"tag":1}}"#; count].join(",");
        assert_eq!(asked(&cancels(most)).len(), most);
        assert_eq!(asked(&cancels(most + 5)).len(), most + 1);
        let items = vec!["0"; most + 5].join(",");
        let append = format!(r#"{{"append":{{"name":"l","items":[{items}]}}}}"#);
        assert_eq!(asked(&format!("{append},{append}")).len(), most + 1);
    }

    #[test]
    fn events_behind_the_end_of_a_turn_are_not_part_of_the_step() {
        let open = r#"{"status":"open","effects":[{"cancel":{"tag":1}}]}"#.to_owned();
        let done = r#"{"status":"done","effects":[{"cancel":{"tag":2}}]}"#.to_owned();
        let ran = Ran::parse(&[open.clone(), done.clone(), done.clone()]).unwrap();
        assert_eq!(ran.events, 2);
        assert_eq!(ran.digest, digest(&[open, done]));
        assert_eq!(ran.outcome.status, Status::Done(None));
        assert_eq!(ran.outcome.asked.len(), 2);
    }

    #[test]
    fn garbage_is_no_outcome() {
        for text in [
            "",
            "null",
            r#"{"status":"open"}"#,
            r#"{"status":"well","effects":[]}"#,
            r#"{"status":"open","effects":[{"format":{"disk":1}}]}"#,
            r#"{"status":"open","effects":[{"cut":{"name":"l","count":-1}}]}"#,
            r#"{"status":"open","effects":[]} and more"#,
        ] {
            assert!(Outcome::parse(text).is_err(), "{text}");
        }
    }
}
