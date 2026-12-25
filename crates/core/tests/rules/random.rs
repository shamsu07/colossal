//! Long runs in larger worlds, with faults at random.

use colossal_core::testing::{ADDRESSES, Dice, stranger};
use colossal_core::{
    AgentChange, AgentId, CodeVersion, Command, Digest, Key, Limits, Money, NewAgent, Price,
    Section, Sending, Tool,
};

use crate::scripts::{HOME, PROVIDER, ROOM, provider, world};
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
            from_outside(&mut world, u64::from(turn), &mut dice);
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

/// Someone outside wants something done, which may be refused.
pub(crate) fn from_outside(world: &mut World, nonce: u64, dice: &mut Dice) {
    let id = AgentId(dice.roll(ADDRESSES).into());
    let text = format!("from outside {nonce}").into_bytes();
    let code = dice.pick(&world.programs());
    let boundary = dice.pick(&[HOME, HOME, ROOM]);
    let command = match dice.roll(16) {
        0..=2 => Command::MakeAgent(NewAgent {
            id,
            boundary,
            code,
            text,
        }),
        3 => Command::AddProgram {
            boundary,
            start: Digest([0; 32]),
            text,
        },
        4 => Command::RemoveProgram { boundary, code },
        5 => {
            let living = world.living();
            let Some(agent) = living.into_iter().find(|agent| agent.id == id) else {
                return;
            };
            let change = AgentChange::Upgrade(code);
            Command::Agent { agent, change }
        }
        6 => Command::PutTool {
            boundary,
            name: dice.pick(&[PROVIDER, "other"]).into(),
            tool: any_tool(dice),
        },
        7 => Command::RemoveTool {
            boundary,
            name: dice.pick(&[PROVIDER, "other"]).into(),
        },
        _ => Command::Message { to: id, text },
    };
    let _ = world.command(command);
}

fn any_tool(dice: &mut Dice) -> Tool {
    let address = dice.pick(&["https://provider.test/", "https://provider.test/b"]);
    let worst = Money(5 + dice.roll(20));
    Tool {
        address: address.parse().unwrap(),
        sending: dice.pick(&[Sending::Repeat, Sending::Repeat, Sending::Once]),
        price: if dice.roll(2) == 0 {
            Price::Fixed(worst)
        } else {
            let name = "prices".into();
            Price::List { name, worst }
        },
        ..provider()
    }
}

impl World {
    fn programs(&self) -> Vec<CodeVersion> {
        let programs = self.state.keys().filter_map(|key| match key {
            Key::Boundary(_, Section::Program(code)) => Some(*code),
            _ => None,
        });
        programs.collect()
    }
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
