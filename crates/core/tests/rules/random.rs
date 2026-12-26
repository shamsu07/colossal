//! Long runs in larger worlds, with faults at random.

use colossal_core::testing::{Dice, NAMES, about, stranger};
use colossal_core::{
    AgentChange, BoundaryChange, BoundaryId, CodeVersion, Command, Door, HashKey, Key, Limits,
    Lock, Money, NewAgent, Place, Price, Section, Sending, Tool, limits,
};

use crate::scripts::{
    HOME, KEY, PROGRAM, PROVIDER, TOP, name, provider, put_program, world_with_key,
};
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
    // In every second run, names meet.
    let key = dice.pick(&[KEY, HashKey::WEAK]);
    let mut world = world_with_key(stranger, TIGHT, key);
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

/// What a person does to a program.
fn any_program(world: &World, boundary: BoundaryId, dice: &mut Dice) -> Command {
    let above = dice.pick(&[TOP, boundary]);
    let name = dice.pick(&[PROGRAM, PROGRAM, "other"]);
    match dice.roll(3) {
        0 => Command::UseVersion {
            boundary: above,
            name: name.into(),
            code: dice.pick(&world.versions()),
        },
        1 => put_program(above, name),
        _ => Command::RemoveProgram {
            boundary,
            name: name.into(),
        },
    }
}

/// Someone outside wants something done, which may be refused.
pub(crate) fn from_outside(world: &mut World, nonce: u64, dice: &mut Dice) {
    let living = world.living();
    let mut text = format!("from outside {nonce}");
    if !living.is_empty() {
        text = format!("{text} about {}", about(dice.pick(&living).id));
    }
    let text = text.into_bytes();
    let program = dice.pick(&[PROGRAM, PROGRAM, "other"]).into();
    let boundary = dice.pick(&world.boundaries());
    let named = dice.pick(&[HOME, boundary]);
    // Boundaries that are deleted take their agents along.
    let new_ones = if living.len() < 4 { 10 } else { 1 };
    let command = match dice.roll(27 + new_ones) {
        27.. => Command::MakeAgent {
            boundary: named,
            new: NewAgent {
                name: name(dice.roll(NAMES)),
                program,
                text,
            },
        },
        1 => {
            // Whatever turn is open now has lost its version then.
            let _ = world.command(put_program(TOP, PROGRAM));
            return world.passes(limits::VERSION);
        }
        2..5 => any_program(world, boundary, dice),
        5 => {
            if living.is_empty() {
                return;
            }
            let agent = dice.pick(&living);
            let change = AgentChange::Program(program);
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
        8 => Command::MakeBoundary {
            parent: boundary,
            name: name(dice.roll(NAMES)),
            limits: Limits::NONE,
        },
        9..=13 => Command::Boundary {
            id: boundary,
            change: any_change(world, boundary, dice),
        },
        _ => Command::Message {
            boundary: named,
            name: name(dice.roll(NAMES)),
            text,
            otherwise_make: (dice.roll(4) == 0).then_some(program),
        },
    };
    let _ = world.command(command);
}

fn any_change(world: &World, boundary: BoundaryId, dice: &mut Dice) -> BoundaryChange {
    match dice.roll(10) {
        0 | 1 => BoundaryChange::Pause,
        2 if boundary != HOME => BoundaryChange::Delete,
        _ => any_lock(world, boundary, dice),
    }
}

/// Mostly a door for what is directly in the boundary.
fn any_lock(world: &World, boundary: BoundaryId, dice: &mut Dice) -> BoundaryChange {
    let members = world.state.keys().filter_map(|key| match key {
        Key::Boundary(id, Section::Member(member)) if *id == boundary => Some(*member),
        _ => None,
    });
    let members: Vec<_> = members.chain([Place::Boundary(HOME)]).collect();
    let (one, other) = (dice.pick(&members), dice.pick(&members));
    let door = match dice.roll(6) {
        0 => Door::Among,
        1 | 2 => Door::Between {
            from: one,
            to: other,
        },
        3 => Door::Out(one),
        4 => Door::In(one),
        _ => Door::InFrom {
            from: Place::Boundary(HOME),
            to: one,
        },
    };
    let lock = dice.pick(&[Lock::Shut, Lock::Open, Lock::Open]);
    BoundaryChange::Lock { door, lock }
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
    /// All but the outermost.
    fn boundaries(&self) -> Vec<BoundaryId> {
        let boundaries = self.state.keys().filter_map(|key| match key {
            Key::Boundary(id, Section::Head) if *id != TOP => Some(*id),
            _ => None,
        });
        boundaries.collect()
    }

    fn versions(&self) -> Vec<CodeVersion> {
        let versions = self.state.keys().filter_map(|key| match key {
            Key::Boundary(_, Section::Version(code)) => Some(*code),
            _ => None,
        });
        versions.collect()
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
