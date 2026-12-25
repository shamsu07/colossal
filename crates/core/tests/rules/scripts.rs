//! Agents' code for the worlds, as functions of what the turn was given so far.

use colossal_core::{
    AgentId, Body, BoundaryId, Caller, CodeVersion, Digest, Effect, Event, Input, Limits, Money,
    Name, NewAgent, Outcome, Record, Request, RequestId, Sending, StepResult, Terms, Time,
};

use crate::world::{Script, World};

/// What every call in these worlds may cost, and does.
pub(crate) const PRICE: Money = Money(5);
/// The outermost boundary, the one in which the agents live, and one inside that.
pub(crate) const TOP: BoundaryId = BoundaryId(1);
pub(crate) const HOME: BoundaryId = BoundaryId(2);
pub(crate) const ROOM: BoundaryId = BoundaryId(3);

const MINUTE: u64 = 60_000;

/// A world with boundaries, where the limits are those of `HOME`.
pub(crate) fn world(script: Script, limits: Limits) -> World {
    let mut world = World::new(script);
    let boundaries = [
        (TOP, None, Limits::NONE),
        (HOME, Some(TOP), limits),
        (ROOM, Some(HOME), Limits::NONE),
    ];
    for (id, parent, limits) in boundaries {
        let record = Record::MakeBoundary { id, parent, limits };
        world.apply(record).unwrap();
    }
    world
}

/// As [`world`], with only so much money for each day.
pub(crate) fn world_with_money(script: Script, day: Money) -> World {
    world(
        script,
        Limits {
            day,
            ..Limits::NONE
        },
    )
}

pub(crate) fn request(world: &World, nonce: u64) -> Request {
    let mut digest = [0; 32];
    digest[..8].copy_from_slice(&nonce.to_be_bytes());
    Request {
        caller: Caller(1),
        id: RequestId {
            made: world.time,
            nonce,
        },
        digest: Digest(digest),
    }
}

impl World {
    /// Makes an agent in `HOME` with a first message.
    pub(crate) fn with_agent(mut self, id: u128, text: &str) -> Self {
        let request = request(&self, u64::try_from(id).unwrap());
        let new = NewAgent {
            id: AgentId(id),
            boundary: HOME,
            code: CodeVersion(1),
            text: text.into(),
        };
        self.apply(Record::MakeAgent { request, new }).unwrap();
        self
    }

    pub(crate) fn with_message(mut self, id: u128, text: &str) -> Self {
        let nonce = 1_000 + text.bytes().map(u64::from).sum::<u64>();
        let request = request(&self, nonce);
        let (to, text) = (AgentId(id), text.into());
        self.apply(Record::Message { request, to, text }).unwrap();
        self
    }
}

pub(crate) fn call(tag: &str, sending: Sending, now: Time) -> Effect {
    Effect::Call {
        tag: tag.into(),
        deadline: Time(now.0 + 10 * MINUTE),
        request: format!("please {tag}").into_bytes(),
        terms: Terms {
            sending,
            worst: PRICE,
            room: 100,
        },
    }
}

/// Adds the messages of a step to the list `seen`, so that named state tells which turns were done.
pub(crate) fn seen(input: &Input) -> Vec<Effect> {
    let append = |text: &Vec<u8>| Effect::Append {
        list: "seen".into(),
        item: text.clone(),
    };
    let texts = input.events.iter().filter_map(|event| match event {
        Event::Message(message) => match &message.body {
            Body::Text(text) => Some(text),
            Body::HelperFailed(_) => None,
        },
        Event::Resolved { .. } | Event::Returned { .. } => None,
    });
    texts.map(append).collect()
}

/// Notes how each wait ended, in values that name them.
fn note_ends(input: &Input, effects: &mut Vec<Effect>) {
    for event in &input.events {
        if let Event::Resolved { tag, outcome, .. } = event {
            effects.push(Effect::Set {
                name: Name(format!("end of {}", tag.0)),
                value: format!("{outcome:?}").into_bytes(),
            });
        }
    }
}

/// Whether the turn began with something new, and not with the late end of an old wait.
fn is_asked(input: &Input) -> bool {
    let is_message = |event| matches!(event, &Event::Message(_));
    input.events.iter().any(is_message)
}

/// Books once, remembers how it went, and is done.
pub(crate) fn booker(inputs: &[Input]) -> StepResult {
    one_call(inputs, Sending::Once)
}

/// The same with a model, which may be asked again.
pub(crate) fn thinker(inputs: &[Input]) -> StepResult {
    one_call(inputs, Sending::Repeat)
}

fn one_call(inputs: &[Input], sending: Sending) -> StepResult {
    let input = &inputs[inputs.len() - 1];
    let mut effects = seen(input);
    note_ends(input, &mut effects);
    if inputs.len() == 1 && is_asked(input) {
        effects.push(call("it", sending, input.given.time));
        return StepResult::Open(effects);
    }
    StepResult::Done(effects)
}

/// Asks two at once, takes the first answer and cancels the other. Then it leaves a timer behind,
/// which begins a turn of its own.
pub(crate) fn racer(inputs: &[Input]) -> StepResult {
    let input = &inputs[inputs.len() - 1];
    let mut effects = seen(input);
    note_ends(input, &mut effects);
    if !is_asked(&inputs[0]) {
        return StepResult::Done(effects);
    }
    if inputs.len() == 1 {
        effects.push(call("quick", Sending::Repeat, input.given.time));
        effects.push(call("sure", Sending::Once, input.given.time));
        return StepResult::Open(effects);
    }
    effects.extend(["quick", "sure"].map(|tag| Effect::Cancel { tag: tag.into() }));
    effects.push(Effect::Timer {
        tag: "later".into(),
        at: Time(input.given.time.0 + MINUTE),
    });
    StepResult::Done(effects)
}

/// Agent 1 asks agent 2 and waits for its reply inside the turn. Agent 2 replies.
pub(crate) fn talker(inputs: &[Input]) -> StepResult {
    let input = &inputs[inputs.len() - 1];
    let mut effects = seen(input);
    let received = inputs.iter().flat_map(|input| &input.events).any(|event| {
        matches!(event, Event::Resolved { outcome, .. } if matches!(outcome, Outcome::Received(_)))
    });
    let is_first = input.agent.id == AgentId(1);
    if !is_first {
        effects.push(Effect::Send {
            to: AgentId(1),
            text: format!("reply {}", input.turn.0).into_bytes(),
        });
        return StepResult::Done(effects);
    }
    let from_outside = inputs[0].events.iter().any(|event| {
        matches!(event, Event::Message(message)
            if matches!(message.from, colossal_core::Sender::Outside(_)))
    });
    if inputs.len() == 1 && from_outside {
        effects.push(Effect::Send {
            to: AgentId(2),
            text: format!("ask {}", input.turn.0).into_bytes(),
        });
        effects.push(Effect::Receive {
            tag: "reply".into(),
            deadline: Time(input.given.time.0 + MINUTE),
        });
        return StepResult::Open(effects);
    }
    effects.push(Effect::Set {
        name: "answered".into(),
        value: received.to_string().into_bytes(),
    });
    StepResult::Done(effects)
}

/// Fails on any message that says so.
pub(crate) fn picky(inputs: &[Input]) -> StepResult {
    let input = &inputs[inputs.len() - 1];
    let effects = seen(input);
    let is_bad =
        |effect: &Effect| matches!(effect, Effect::Append { item, .. } if item.starts_with(b"bad"));
    if effects.iter().any(is_bad) {
        return StepResult::Failed("a bad message".to_owned());
    }
    StepResult::Done(effects)
}
