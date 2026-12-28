//! Where two results of the same step part, in words.

use std::fmt::Debug;

use colossal_core::{Effect, NewCall, StepResult};

/// So much is shown of a long text, from a bit before the place where the two part.
const LENGTH: usize = 160;
const BEFORE: usize = 40;

/// One thing that a step asked for: what it is, its text, and all else there is to it.
#[derive(Debug, PartialEq, Eq)]
struct Deed([String; 3]);

/// The first thing that isn't the same, as it was and as it is.
pub(super) fn first_difference(then: &StepResult, now: &StepResult) -> (String, String) {
    let (then, now) = (deeds(then), deeds(now));
    let mut pairs = then.iter().zip(&now);
    pairs.find(|(then, now)| then != now).map_or_else(
        || {
            ["bytes that are no text", "others that are no text"]
                .map(str::to_owned)
                .into()
        },
        |(then, now)| then.apart(now),
    )
}

fn deeds(result: &StepResult) -> Vec<Deed> {
    let deed = |what: &str, text: &[u8]| Deed::new(what, text, &());
    let (effects, end) = match result {
        StepResult::Open(effects) => (&effects[..], deed("waits for what it asked for", &[])),
        StepResult::Done { effects, reply } => (&effects[..], deed("is done and replies", reply)),
        StepResult::Failed(error) => (&[][..], deed("fails", error.as_bytes())),
    };
    effects.iter().map(Deed::of).chain([end]).collect()
}

impl Deed {
    fn new(what: impl Into<String>, text: &[u8], rest: &impl Debug) -> Self {
        let text = String::from_utf8_lossy(text).into_owned();
        Self([what.into(), text, format!("{rest:?}")])
    }

    fn of(effect: &Effect) -> Self {
        match effect {
            Effect::Set { name, value } => Self::new(format!("sets {}", name.0), value, &()),
            Effect::Append { list, item } => {
                Self::new(format!("adds to the list {}", list.0), item, &())
            }
            Effect::Call(NewCall {
                tag,
                tool,
                address,
                content,
                less,
            }) => Self::new(format!("calls {address}"), content, &(tag, tool, less)),
            Effect::Ask {
                tag,
                deadline,
                question,
                room,
            } => Self::new("asks a person", question, &(tag, deadline, room)),
            Effect::Send { to, text } => Self::new("sends a message", text, to),
            Effect::Make { within, new } => {
                let what = format!("makes the agent {}", new.name.0);
                Self::new(what, &new.text, &(within, &new.setup))
            }
            Effect::Delete { .. } | Effect::Cut { .. } => {
                Self::new("deletes something that it kept", &[], effect)
            }
            Effect::Timer { .. } | Effect::Receive { .. } | Effect::Cancel { .. } => {
                Self::new("changes what it waits for", &[], effect)
            }
            Effect::MakeBoundary { .. }
            | Effect::DeleteBoundary { .. }
            | Effect::Lock { .. }
            | Effect::Hand { .. }
            | Effect::TakeBack { .. } => Self::new("changes a boundary of its own", &[], effect),
            Effect::End | Effect::EndHelper { .. } => Self::new("ends an agent", &[], effect),
        }
    }

    fn apart(&self, other: &Self) -> (String, String) {
        let mut parts = self.0.iter().zip(&other.0);
        let part = parts.position(|(own, other)| own != other).unwrap_or(0);
        let (own, others) = (self.0[part].chars(), other.0[part].chars());
        let same = own.zip(others).take_while(|(own, other)| own == other);
        let from = same.count().saturating_sub(BEFORE);
        (self.show(part, from), other.show(part, from))
    }

    /// Shows one of the parts from this character on.
    fn show(&self, part: usize, from: usize) -> String {
        let Self([what, ..]) = self;
        if part == 0 {
            return what.clone();
        }
        let mut rest = self.0[part].chars().skip(from);
        let text: String = rest.by_ref().take(LENGTH).collect();
        let before = if from > 0 { "…" } else { "" };
        let after = if rest.next().is_some() { "…" } else { "" };
        format!("{what}: {before}{text}{after}")
    }
}

#[cfg(test)]
mod tests {
    use colossal_core::Time;

    use super::*;

    fn done(effects: Vec<Effect>, reply: &str) -> StepResult {
        let reply = reply.into();
        StepResult::Done { effects, reply }
    }

    fn set(value: &str) -> Effect {
        Effect::Set {
            name: "color".into(),
            value: value.into(),
        }
    }

    fn timer(at: u64) -> Effect {
        Effect::Timer {
            tag: "nap".into(),
            at: Time(at),
        }
    }

    #[test]
    fn the_first_thing_that_differs_is_shown() {
        let long = "x".repeat(1_000);
        let (red, blue) = (format!("{long}red{long}"), format!("{long}blue{long}"));
        let shown = |end: &str| {
            let after = "x".repeat(LENGTH - BEFORE - end.len());
            format!("sets color: …{}{end}{after}…", "x".repeat(BEFORE))
        };
        let same = set("same");
        for (then, now, right) in [
            (
                done(vec![same.clone(), set(&red)], "yes"),
                done(vec![same.clone(), set(&blue)], "no"),
                (shown("red"), shown("blue")),
            ),
            (
                done(vec![same.clone()], "yes"),
                done(vec![same.clone()], "no"),
                (
                    "is done and replies: yes".to_owned(),
                    "is done and replies: no".to_owned(),
                ),
            ),
            (
                done(vec![same.clone()], "yes"),
                StepResult::Open(vec![same.clone()]),
                (
                    "is done and replies".to_owned(),
                    "waits for what it asked for".to_owned(),
                ),
            ),
        ] {
            assert_eq!(first_difference(&then, &now), right);
        }
    }

    #[test]
    fn what_has_no_words_is_shown_as_it_is() {
        let [then, now] = [1, 2].map(|at| StepResult::Open(vec![timer(at)]));
        let (then, now) = first_difference(&then, &now);
        assert!(
            then.contains("Time(1)") && now.contains("Time(2)"),
            "{then} {now}"
        );
    }
}
