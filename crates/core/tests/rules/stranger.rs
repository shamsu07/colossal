//! Code that does anything it is allowed to, and some of what it isn't.

use colossal_core::{
    AgentId, CodeVersion, Effect, Input, Money, Name, NewAgent, Sending, StepResult, Terms, Time,
};

use crate::scripts::{HOME, ROOM, TOP, seen};
use crate::world::hash;

/// `SplitMix64`.
pub(crate) struct Dice(pub(crate) u64);

impl Dice {
    pub(crate) fn roll(&mut self, sides: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (mixed ^ (mixed >> 31)) % sides
    }

    pub(crate) fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        let sides = u64::try_from(from.len()).unwrap();
        from[usize::try_from(self.roll(sides)).unwrap()]
    }
}

/// How many addresses there are for the agents of these worlds.
pub(crate) const ADDRESSES: u64 = 12;

/// Its dice fall by all that it was given, so the slightest difference changes what it does.
pub(crate) fn stranger(inputs: &[Input]) -> StepResult {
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
    StepResult::Done(effects)
}

fn any_name(dice: &mut Dice) -> Name {
    dice.pick(&["a", "b", "c"]).into()
}

fn any_effect(input: &Input, place: u64, dice: &mut Dice) -> Effect {
    let size = usize::try_from(dice.roll(300)).unwrap();
    // Texts differ from each other, so that each can be followed.
    let mut text =
        format!("{}:{}:{}:{place}", input.agent, input.turn.0, input.step.0).into_bytes();
    text.resize(text.len() + size, b' ');
    let id = AgentId(dice.roll(ADDRESSES).into());
    match dice.roll(12) {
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
        7 => Effect::Send { to: id, text },
        8 => Effect::Make(NewAgent {
            id,
            boundary: dice.pick(&[HOME, HOME, HOME, ROOM, ROOM, ROOM, ROOM, TOP]),
            code: CodeVersion(1),
            text,
        }),
        9 => Effect::End { id },
        _ => any_wait(input, dice),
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
        _ => Effect::Call {
            tag,
            deadline,
            request: vec![b'r'; 100],
            terms: Terms {
                sending: dice.pick(&[Sending::Repeat, Sending::Keyed, Sending::Once]),
                worst: Money(1 + dice.roll(20)),
                // The answers have four bytes, so some are too large.
                room: dice.pick(&[2, 100, 2_000]),
            },
        },
    }
}
