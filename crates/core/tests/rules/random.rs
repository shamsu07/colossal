//! Long runs in larger worlds, with faults at random.

use std::num::NonZeroU64;

use colossal_core::testing::{Dice, NAMES, about, any_setup, levels, people, stranger};
use colossal_core::{
    AgentChange, BoundaryChange, BoundaryId, Caller, CodeVersion, Command, Door, HashKey, Key,
    Limits, Lock, Money, Name, NewAgent, Place, Price, RecordNumber, Right, Section, Sending, Tool,
    limits, offered_program, offered_tool,
};

use crate::scripts::{
    HOME, KEY, PROGRAM, PROVIDER, TOP, add_person, name, provider, put_program, world_with_key,
};
use crate::tool_keys::{put_key, remove_key};
use crate::world::World;

/// Limits so tight that everything runs out now and then.
const TIGHT: Limits = Limits {
    day: Money(200),
    month: Money(500),
    all: Money(2_000),
    agents: 8,
    bytes: 10_000,
    steps: NonZeroU64::new(50).unwrap(),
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
    match dice.roll(5) {
        0 => Command::UseVersion {
            boundary: above,
            name: name.into(),
            code: dice.pick(&world.versions()),
        },
        1 => put_program(above, name),
        3 | 4 => match offered_program(&world.state, boundary, &name.into()).unwrap() {
            Some((_, program)) => Command::TakeProgram {
                boundary,
                name: name.into(),
                code: program.current,
            },
            None => put_program(boundary, name),
        },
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
    let setup = any_setup(dice);
    let boundary = dice.pick(&world.boundaries());
    let named = dice.pick(&[HOME, boundary]);
    // Boundaries that are deleted take their agents along.
    let new_ones = if living.len() < 4 { 10 } else { 1 };
    let command = match dice.roll(33 + new_ones) {
        27..33 => about_people(world, boundary, dice),
        33.. => Command::MakeAgent {
            boundary: named,
            new: NewAgent {
                name: name(dice.roll(NAMES)),
                setup,
                text,
            },
        },
        1 => {
            // Whatever turn is open now has lost its version then.
            let _ = world.command(put_program(TOP, PROGRAM));
            return world.passes(limits::VERSION);
        }
        2..5 => any_program(world, boundary, dice),
        5 if !living.is_empty() => Command::Agent {
            agent: dice.pick(&living),
            change: AgentChange::Program(setup.program),
        },
        6 | 7 => about_tools(dice.pick(&[TOP, boundary]), dice),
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
            otherwise_make: (dice.roll(4) == 0).then_some(setup),
        },
    };
    let _ = match dice.roll(8) {
        0 => world.ask(dice.pick(&world.people()), command),
        _ => world.command(command),
    };
}

fn about_tools(boundary: BoundaryId, dice: &mut Dice) -> Command {
    let name = dice.pick(&[PROVIDER, "other"]).into();
    match dice.roll(6) {
        0 => remove_key(boundary, PROVIDER),
        1 => put_key(boundary, PROVIDER, 40),
        2 | 3 => Command::RemoveTool { boundary, name },
        _ => Command::PutTool {
            boundary,
            name,
            tool: any_tool(dice),
        },
    }
}

pub(crate) fn about_people(world: &mut World, boundary: BoundaryId, dice: &mut Dice) -> Command {
    let id = boundary;
    let people = world.people();
    let change = |change| Command::Boundary { id, change };
    match dice.roll(9) {
        0 | 1 => {
            let rights: Vec<_> = Right::ALL
                .into_iter()
                .filter(|_| dice.roll(3) > 0)
                .collect();
            add_person(boundary, &rights)
        }
        2 => Command::RemovePerson {
            person: dice.pick(&people),
        },
        3 => {
            world.brings_programs(boundary);
            let all = add_person(boundary, &Right::ALL);
            let two = [all.clone(), all].map(|person| {
                let _ = world.command(person);
                RecordNumber(world.records)
            });
            let _ = world.command(change(BoundaryChange::Entrust(two)));
            change(BoundaryChange::Show)
        }
        4 | 5 => change(BoundaryChange::Show),
        6 => change(BoundaryChange::Hide),
        _ => Command::Look { boundary },
    }
}

pub(crate) fn any_change(world: &World, boundary: BoundaryId, dice: &mut Dice) -> BoundaryChange {
    let tool = Name::from(dice.pick(&[PROVIDER, "other"]));
    match dice.roll(15) {
        0 | 1 => BoundaryChange::Pause,
        2 if boundary != HOME => BoundaryChange::Delete,
        3 | 4 => BoundaryChange::Hand(tool),
        5 => BoundaryChange::TakeBack(tool),
        6 => BoundaryChange::OwnTools(dice.pick(&[Lock::Shut, Lock::Open, Lock::Open])),
        7 => match offered_tool(&world.state, boundary, &tool).unwrap() {
            Ok(line) => BoundaryChange::Accept { tool, line },
            Err(_) => BoundaryChange::Hand(tool),
        },
        _ => any_lock(world, boundary, dice),
    }
}

/// Mostly a door for what is directly in the boundary.
pub(crate) fn any_lock(world: &World, boundary: BoundaryId, dice: &mut Dice) -> BoundaryChange {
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
        ask_first: dice.roll(4) == 0,
        ..provider()
    }
}

impl World {
    /// What runs inside comes from inside from now on.
    fn brings_programs(&mut self, boundary: BoundaryId) {
        let _ = self.command(put_program(boundary, PROGRAM));
        for agent in self.living() {
            let is_inside =
                levels(&self.state, Place::Agent(agent)).contains(&Place::Boundary(boundary));
            if is_inside {
                let _ = self.change(agent, AgentChange::Program(PROGRAM.into()));
            }
        }
    }

    fn people(&self) -> Vec<Caller> {
        people(&self.state).map(|(caller, _)| caller).collect()
    }

    /// All but the outermost.
    pub(crate) fn boundaries(&self) -> Vec<BoundaryId> {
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
