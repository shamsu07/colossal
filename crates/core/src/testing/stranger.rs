//! Code that does anything it is allowed to, and some of what it isn't.

use std::num::NonZeroU64;

use crate::{
    AgentId, Body, Effect, Event, Input, Less, Limits, Lock, Member, Money, Name, NewAgent,
    NewCall, Outcome, OwnDoor, Recipient, Sender, Sending, Setup, StepResult, Time, Within,
};

use super::hash;
use super::scripts::{PROGRAM, PROVIDER, done, seen};

/// `SplitMix64`.
#[derive(Clone, Debug)]
pub struct Dice(pub u64);

impl Dice {
    pub fn roll(&mut self, sides: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (mixed ^ (mixed >> 31)) % sides
    }

    pub fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        let sides = u64::try_from(from.len()).unwrap();
        from[usize::try_from(self.roll(sides)).unwrap()]
    }
}

/// How many names there are for the agents of these worlds.
pub const NAMES: u64 = 6;

/// What a text says about an agent, so that whoever reads it can write to that one.
pub fn about(agent: AgentId) -> String {
    format!("{:032x}", agent.0)
}

/// Whom it has heard of: itself, those who wrote to it, and those that they wrote about.
fn heard_of(input: &Input) -> Vec<AgentId> {
    let mut ids = vec![input.agent.id];
    for event in &input.events {
        let (Event::Message(message)
        | Event::Resolved {
            outcome: Outcome::Received(message),
            ..
        }) = event
        else {
            continue;
        };
        if let Sender::Agent(from) = message.from.sender() {
            ids.push(from.id);
        }
        if let Body::Text(text) = &message.body {
            let words = str::from_utf8(text).unwrap().split([' ', ':']);
            let numbers = words.filter(|word| word.len() == 32);
            ids.extend(numbers.filter_map(|it| u128::from_str_radix(it, 16).ok().map(AgentId)));
        }
    }
    ids
}

/// Someone it has heard of, or a guess close to its own id.
fn any_receiver(input: &Input, dice: &mut Dice) -> Recipient {
    if dice.roll(3) == 0 {
        return Recipient::Helper(any_name(dice));
    }
    let guess = input.agent.id.0 & !7 | u128::from(dice.roll(8));
    let mut ids = heard_of(input);
    ids.push(AgentId(guess));
    Recipient::Agent(dice.pick(&ids))
}

/// Its dice fall by all that it was given, so the slightest difference changes what it does.
pub fn stranger(inputs: &[Input]) -> StepResult {
    let input = &inputs[inputs.len() - 1];
    let mut dice = Dice(hash(&input));
    if dice.roll(20) == 0 {
        return StepResult::Failed("a bad day".to_owned());
    }
    let mut effects = seen(input);
    for place in 0..dice.roll(5) {
        effects.push(any_effect(input, place, &mut dice));
    }
    if inputs.len() < 6 && dice.roll(3) > 0 {
        effects.push(any_wait(input, &mut dice));
        return StepResult::Open(effects);
    }
    done(effects)
}

fn any_name(dice: &mut Dice) -> Name {
    dice.pick(&["a", "b", "c"]).into()
}

/// Mostly the agent itself, since a step fails that names a boundary which isn't there.
fn any_within(dice: &mut Dice) -> Within {
    match dice.roll(12) {
        0 => Within::Boundary(any_name(dice)),
        _ => Within::Itself,
    }
}

/// What a new agent is, with limits in every second case.
pub fn any_setup(dice: &mut Dice) -> Setup {
    let program = dice.pick(&[PROGRAM, PROGRAM, PROGRAM, "other"]).into();
    let limits = any_limits(dice);
    Setup { program, limits }
}

fn any_limits(dice: &mut Dice) -> Limits {
    match dice.roll(2) {
        0 => Limits::NONE,
        _ => Limits {
            day: Money(dice.roll(40)),
            all: Money(dice.roll(100)),
            agents: dice.roll(4),
            bytes: dice.roll(4_000),
            steps: NonZeroU64::new(1 + dice.roll(20)).expect("at least 1"),
            ..Limits::NONE
        },
    }
}

fn any_effect(input: &Input, place: u64, dice: &mut Dice) -> Effect {
    let size = usize::try_from(dice.roll(300)).unwrap();
    // Texts differ from each other, so that each can be followed.
    let mut text =
        format!("{}:{}:{}:{place}", input.agent, input.turn.0, input.step.0).into_bytes();
    text.resize(text.len() + size, b' ');
    match dice.roll(18) {
        0 | 1 => Effect::Set {
            name: any_name(dice),
            value: vec![b'v'; size],
        },
        2 => Effect::Delete {
            name: any_name(dice),
        },
        3 | 4 => Effect::Append {
            list: any_name(dice),
            item: vec![b'i'; size],
        },
        5 => Effect::Cut {
            list: any_name(dice),
            items: dice.roll(4),
        },
        6 => Effect::Cancel {
            tag: any_name(dice),
        },
        7 => Effect::Send {
            to: any_receiver(input, dice),
            text,
        },
        8 => Effect::Make {
            within: any_within(dice),
            new: NewAgent {
                name: any_name(dice),
                setup: any_setup(dice),
                text,
            },
        },
        10 => Effect::MakeBoundary {
            name: any_name(dice),
            within: any_within(dice),
            limits: any_limits(dice),
        },
        11 if dice.roll(4) == 0 => Effect::DeleteBoundary {
            name: any_name(dice),
        },
        9 => match dice.roll(4) {
            0 => Effect::End,
            _ => Effect::EndHelper {
                name: any_name(dice),
            },
        },
        13 => any_hand(dice),
        12 => Effect::Lock {
            within: any_within(dice),
            door: any_door(dice),
            lock: dice.pick(&[Lock::Shut, Lock::Open, Lock::Open]),
        },
        _ => any_wait(input, dice),
    }
}

fn any_hand(dice: &mut Dice) -> Effect {
    let (to, tool) = (any_name(dice), PROVIDER.into());
    match dice.roll(3) {
        0 => Effect::TakeBack { from: to, tool },
        _ => Effect::Hand { to, tool },
    }
}

/// Mostly the inside, since a step fails that names something which isn't there.
fn any_door(dice: &mut Dice) -> OwnDoor {
    let mut member = || match dice.roll(3) {
        0 => Member::Boundary(any_name(dice)),
        _ => Member::Helper(any_name(dice)),
    };
    let (one, other) = (member(), member());
    match dice.roll(12) {
        0 => OwnDoor::Between {
            from: one,
            to: other,
        },
        1 => OwnDoor::Out(one),
        2 => OwnDoor::In(one),
        _ => OwnDoor::Among,
    }
}

fn any_wait(input: &Input, dice: &mut Dice) -> Effect {
    let tag = any_name(dice);
    let deadline = Time(input.given.time.0 + dice.roll(600_000));
    match dice.roll(8) {
        0 => Effect::Timer { tag, at: deadline },
        1 => Effect::Ask {
            tag,
            deadline,
            question: b"may I?".to_vec(),
            room: 10,
        },
        2 => Effect::Receive { tag, deadline },
        _ => Effect::Call(NewCall {
            tag,
            tool: dice
                .pick(&[None, None, Some(PROVIDER), Some("other")])
                .map(Name::from),
            address: dice
                .pick(&[
                    "https://provider.test/a",
                    "https://provider.test/b/c",
                    "nowhere",
                ])
                .to_owned(),
            content: vec![b'r'; 100],
            less: Less {
                sending: Some(dice.pick(&[Sending::Repeat, Sending::Keyed, Sending::Once])),
                worst: Some(Money(1 + dice.roll(20))),
                // The answers have four bytes, so some are too large.
                room: Some(dice.pick(&[2, 100, 2_000])),
                deadline: Some(deadline),
            },
        }),
    }
}
