//! Long runs in larger worlds, with faults at random.

use colossal_core::testing::{ADDRESSES, Dice, stranger};
use colossal_core::{AgentId, CodeVersion, Limits, Money, NewAgent, Record};

use crate::scripts::{HOME, request, world};
use crate::world::World;

/// Limits so tight that everything runs out now and then.
const TIGHT: Limits = Limits {
    day: Money(200),
    month: Money(500),
    all: Money(2_000),
    agents: 8,
    bytes: 10_000,
};

/// Runs the world with this seed for a while, then without faults to its end.
fn run(seed: u64, moves: u32) {
    let mut dice = Dice(seed);
    let mut world = world(stranger, TIGHT);
    for turn in 0..moves {
        if dice.roll(8) == 0 {
            ask(&mut world, u64::from(turn), &mut dice);
        }
        let quiet = world.moves();
        let late = world.late_moves();
        let choice = match dice.roll(20) {
            0 | 1 => world.faults(),
            2 => late,
            _ if quiet.is_empty() => late,
            _ => quiet,
        };
        if !choice.is_empty() {
            let index = dice.roll(u64::try_from(choice.len()).unwrap());
            world.make(choice[usize::try_from(index).unwrap()].clone());
        }
    }
    loop {
        let mut choice = world.moves();
        if choice.is_empty() {
            choice = world.late_moves();
        }
        match choice.pop() {
            Some(it) => world.make(it),
            None => break,
        }
    }
    world.check_end();
}

/// Someone outside makes an agent or writes to one, which may be refused.
pub(crate) fn ask(world: &mut World, nonce: u64, dice: &mut Dice) {
    let id = AgentId(dice.roll(ADDRESSES).into());
    let request = request(world, nonce);
    let text = format!("from outside {nonce}").into_bytes();
    let record = if dice.roll(3) == 0 {
        let new = NewAgent {
            id,
            boundary: HOME,
            code: CodeVersion(1),
            text,
        };
        Record::MakeAgent { request, new }
    } else {
        let to = id;
        Record::Message { request, to, text }
    };
    let _ = world.apply(record);
}

/// `COLOSSAL_SEED=7` runs that seed alone, and `COLOSSAL_SEEDS=200` runs more of them.
#[test]
fn strangers_never_break_a_rule() {
    let number = |name| std::env::var(name).ok().map(|text| text.parse().unwrap());
    let seeds = match number("COLOSSAL_SEED") {
        Some(seed) => seed..seed + 1,
        None => 0..number("COLOSSAL_SEEDS").unwrap_or(20),
    };
    for seed in seeds {
        println!("seed {seed}");
        run(seed, 2_000);
    }
}
