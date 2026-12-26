//! Small trees of every shape, with every wall in them worked out twice: by the rules, and by the
//! plain models in `testing`, which follow the words of `boundaries.md`.

use colossal_core::testing::{Dice, is_allowed, levels, people, reached, stranger};
use colossal_core::{
    AgentRef, BoundaryChange, BoundaryId, Command, Door, Effect, Key, Life, Limits, Lock, Member,
    Millis, Name, NewAgent, Next, OwnDoor, Part, Place, Record, Seed, Task, Within, check_right,
    find_tool, is_running, limits, next_input, tasks, wall_between,
};

use crate::by_hand::step_of;
use crate::random::{about_people, any_change, any_lock, from_outside};
use crate::scripts::{
    HOME, KEY, PROVIDER, TOP, add_person, done, make, new_agent, put_program, world_with_key,
};
use crate::world::World;

const NAMES: [&str; 6] = ["a", "b", "c", "d", "e", "f"];

/// What one agent does to build something inside itself, mostly with what is there already. It may
/// fail, as when a name is taken.
fn any_work(own: &[Member], dice: &mut Dice) -> Effect {
    let new = Name::from(dice.pick(&NAMES));
    let helpers = own.iter().filter_map(|member| match member {
        Member::Helper(name) => Some(name),
        Member::Boundary(_) => None,
    });
    let boundaries = own.iter().filter_map(|member| match member {
        Member::Boundary(name) => Some(name),
        Member::Helper(_) => None,
    });
    let mut any_of = |names: Vec<&Name>| match names[..] {
        [] => new.clone(),
        _ => dice.pick(&names).clone(),
    };
    let (helper, boundary) = (any_of(helpers.collect()), any_of(boundaries.collect()));
    let within = match dice.roll(2) {
        0 if own.contains(&Member::Boundary(boundary.clone())) => {
            Within::Boundary(boundary.clone())
        }
        _ => Within::Itself,
    };
    let members: Vec<_> = own.iter().collect();
    if members.is_empty() || dice.roll(2) == 0 {
        let new = NewAgent {
            name: new,
            ..new_agent(1, "help")
        };
        return match dice.roll(3) {
            0 => Effect::MakeBoundary {
                name: new.name,
                within,
                limits: Limits::NONE,
            },
            _ => Effect::Make { within, new },
        };
    }
    let (from, to) = (dice.pick(&members).clone(), dice.pick(&members).clone());
    match dice.roll(10) {
        0 => Effect::EndHelper { name: helper },
        1 => Effect::DeleteBoundary { name: boundary },
        2 | 3 => Effect::Hand {
            to: boundary,
            tool: PROVIDER.into(),
        },
        _ => Effect::Lock {
            within,
            door: match dice.roll(5) {
                0 => OwnDoor::Among,
                1 => OwnDoor::Between { from, to },
                2 => OwnDoor::In(to),
                _ => OwnDoor::Out(from),
            },
            lock: dice.pick(&[Lock::Shut, Lock::Open, Lock::Open, Lock::Open]),
        },
    }
}

impl World {
    /// Opens the first wall between any two agents, as far as people can.
    fn opens_a_wall(&mut self, dice: &mut Dice) {
        let living = self.living();
        if living.is_empty() {
            return;
        }
        let (from, to) = (dice.pick(&living), dice.pick(&living));
        while let Some(wall) = wall_between(&self.state, from, to).unwrap()
            && let Place::Boundary(id) = wall.at
            && dice.roll(6) > 0
        {
            let door = match wall.door {
                Door::InFrom { to, .. } if dice.roll(3) == 0 => Door::In(to),
                Door::Between { .. } if dice.roll(3) == 0 => Door::Among,
                door => door,
            };
            let lock = Lock::Open;
            let change = BoundaryChange::Lock { door, lock };
            if self.command(Command::Boundary { id, change }).is_err() {
                break;
            }
            let next = wall_between(&self.state, from, to).unwrap();
            assert_ne!(next, Some(wall), "it is open now");
        }
    }

    /// What an agent has made and not deleted, by its own names.
    fn made_by(&self, agent: AgentRef) -> impl Iterator<Item = Member> {
        self.state.keys().filter_map(move |key| match key {
            Key::Agent(maker, Part::Helper(name)) if *maker == agent => {
                Some(Member::Helper(name.clone()))
            }
            Key::Agent(maker, Part::Boundary(name)) if *maker == agent => {
                Some(Member::Boundary(name.clone()))
            }
            _ => None,
        })
    }

    /// Any agent that has something to do takes a step.
    fn works(&mut self, dice: &mut Dice) {
        let ready: Vec<_> = tasks(&self.state)
            .map_while(|task| match task.unwrap() {
                Task::Step(agent) => Some(agent),
                _ => None,
            })
            .collect();
        if ready.is_empty() {
            return;
        }
        let agent = dice.pick(&ready);
        let next = next_input(&self.state, agent, self.time, Seed([0; 32])).unwrap();
        if let Next::Step(input) = next {
            let own: Vec<_> = self.made_by(agent).collect();
            let effects = (0..=dice.roll(2)).map(|_| any_work(&own, dice)).collect();
            self.apply(Record::Step(step_of(input, done(effects))))
                .unwrap();
        }
    }

    /// Someone changes the tree, or tries to.
    fn changes(&mut self, nonce: u64, dice: &mut Dice) {
        let boundary = dice.pick(&self.boundaries());
        let command = match dice.roll(18) {
            0..=4 => return self.works(dice),
            10..=13 => return self.opens_a_wall(dice),
            14 => return from_outside(self, nonce, dice),
            15..=17 => about_people(self, boundary, dice),
            5 => Command::MakeBoundary {
                parent: dice.pick(&[TOP, boundary, boundary]),
                name: format!("boundary {nonce}").as_str().into(),
                limits: Limits::NONE,
            },
            6..=8 => make(nonce, boundary, "build something"),
            9 => Command::Boundary {
                id: boundary,
                change: any_change(self, boundary, dice),
            },
            _ => Command::Boundary {
                id: dice.pick(&[TOP, boundary]),
                change: any_lock(self, boundary, dice),
            },
        };
        let _ = self.command(command);
    }

    fn check_messages(&self) {
        let living = self.living();
        for from in &living {
            let reached = reached(&self.state, *from);
            for to in &living {
                let wall = wall_between(&self.state, *from, *to).unwrap();
                let is_reached = reached.contains(to);
                assert_eq!(wall.is_none(), is_reached, "{from} to {to}: {wall:?}");
            }
        }
    }

    /// Nothing that an agent makes gets anywhere outside of it, or has a tool, that the agent
    /// doesn't. And it counts wherever the agent does.
    fn check_made(&self) {
        for made in self.living() {
            let Some(maker) = self.head(made).maker else {
                continue;
            };
            let is_inside = |agent: &AgentRef| {
                levels(&self.state, Place::Agent(*agent)).contains(&Place::Agent(maker))
            };
            let own = reached(&self.state, maker);
            let mut others = reached(&self.state, made).into_iter();
            let further = others.find(|agent| !is_inside(agent) && !own.contains(agent));
            assert_eq!(further, None, "{made} gets further than {maker}");
            for name in [PROVIDER, "other"] {
                let address = "https://provider.test/b";
                let tool =
                    |agent| find_tool(&self.state, agent, address, Some(&name.into())).unwrap();
                if let Ok(found) = tool(made) {
                    assert_eq!(tool(maker), Ok(found), "{made} has more than {maker}");
                }
            }
            let around = levels(&self.state, Place::Agent(made));
            let of_maker = levels(&self.state, Place::Agent(maker));
            assert!(around.ends_with(&of_maker), "{made} is outside of {maker}");
        }
    }

    fn check_people(&self) {
        for (caller, _) in people(&self.state) {
            for id in self.boundaries() {
                let change = |change| Command::Boundary { id, change };
                let commands = [
                    Command::Look { boundary: id },
                    make(1, id, "hello"),
                    put_program(id, "program"),
                    add_person(id, &[]),
                    change(BoundaryChange::Pause),
                    change(BoundaryChange::Delete),
                    change(BoundaryChange::Limit(Limits::NONE)),
                    change(BoundaryChange::Show),
                ];
                for command in commands {
                    let is_right = check_right(&self.state, caller, &command, self.time).is_ok();
                    let expected = is_allowed(&self.state, caller, &command, self.time);
                    assert_eq!(is_right, expected, "{caller:?}: {command:?}");
                }
            }
        }
    }

    /// One boundary that stands still stops everything inside.
    fn check_running(&self) {
        for agent in self.living() {
            let around = levels(&self.state, Place::Agent(agent));
            let stops = |level: &Place| match level {
                Place::Boundary(id) => self.boundary(*id).life != Life::Running,
                Place::Agent(_) => false,
            };
            let is_stopped = around.iter().any(stops);
            let boundary = self.head(agent).boundary;
            assert_eq!(is_running(&self.state, boundary).unwrap(), !is_stopped);
            let next = next_input(&self.state, agent, self.time, Seed([0; 32])).unwrap();
            assert!(!is_stopped || next == Next::Nothing, "{agent} goes on");
        }
    }

    /// Deletes a boundary, and waits until nobody can ask about it any more.
    fn check_deletion(&mut self, id: BoundaryId) {
        let inside: Vec<_> = self
            .places()
            .filter(|place| self.is_in(*place, id))
            .collect();
        let _ = self.command(Command::Boundary {
            id,
            change: BoundaryChange::Delete,
        });
        for agent in self.living() {
            let runs = next_input(&self.state, agent, self.time, Seed([0; 32])).unwrap();
            assert!(!self.is_in(Place::Agent(agent), id) || runs == Next::Nothing);
        }
        let end = self.time.after(Millis(3 * limits::VERSION.0));
        while let Some(time) = self.next_due().filter(|time| *time < end) {
            self.time = self.time.max(time);
            self.apply(Record::Tick).unwrap();
        }
        let left = self.places().find(|place| inside.contains(place));
        assert_eq!(left, None, "it is still there without {id}");
    }

    fn places(&self) -> impl Iterator<Item = Place> {
        self.state.keys().filter_map(Key::owner)
    }

    fn is_in(&self, place: Place, id: BoundaryId) -> bool {
        self.budget(place).is_some() && levels(&self.state, place).contains(&Place::Boundary(id))
    }
}

fn check_tree(seed: u64) {
    let mut dice = Dice(seed);
    let mut world = world_with_key(stranger, Limits::NONE, KEY);
    for nonce in 100..160 {
        world.changes(nonce, &mut dice);
        world.time = world.time.after(Millis(1));
    }
    world.check_messages();
    world.check_made();
    world.check_people();
    world.check_running();
    let boundaries: Vec<_> = world
        .boundaries()
        .into_iter()
        .filter(|id| *id != HOME)
        .collect();
    if !boundaries.is_empty() {
        world.check_deletion(dice.pick(&boundaries));
    }
}

/// `COLOSSAL_SEED=7` grows that tree alone, and `COLOSSAL_SEEDS=10000` grows more of them.
#[test]
fn both_ways_of_working_out_the_walls_agree() {
    let number = |name| std::env::var(name).ok().map(|text| text.parse().unwrap());
    let seeds = match number("COLOSSAL_SEED") {
        Some(seed) => seed..seed + 1,
        None => 0..number("COLOSSAL_SEEDS").unwrap_or(50),
    };
    for seed in seeds {
        println!("seed {seed}");
        check_tree(seed);
    }
}
