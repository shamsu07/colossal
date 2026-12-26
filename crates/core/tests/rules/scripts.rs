//! Worlds with boundaries and agents in them, for the scripts that run there.

use colossal_core::{
    AgentChange, AgentRef, BoundaryChange, BoundaryId, Caller, Command, Digest, Door, Effect,
    HashKey, Key, Limits, Lock, Money, NewAgent, Record, Refusal, Request, RequestId, Within,
};

use crate::world::World;

pub(crate) use colossal_core::testing::scripts::{
    CODE, HOME, KEY, PROVIDER, ROOM, Script, TOP, begin, booker, call, done, groundwork, id, name,
    picky, provider, racer, talker, thinker, to,
};

/// A world with boundaries, where the limits are those of `HOME`.
pub(crate) fn world(script: Script, limits: Limits) -> World {
    world_with_key(script, limits, KEY)
}

pub(crate) fn world_with_key(script: Script, limits: Limits, key: HashKey) -> World {
    let mut world = World::new(script);
    for mut command in groundwork(limits) {
        if let Command::Begin { key: usual, .. } = &mut command {
            *usual = key;
        }
        world.command(command).unwrap();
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

/// A message to agent 1 in `HOME`.
pub(crate) fn message(request: Request, text: Vec<u8>) -> Record {
    Record::Outside {
        request,
        command: to(HOME, 1, text),
    }
}

/// Makes an agent.
pub(crate) fn make(id: u64, boundary: BoundaryId, text: &str) -> Command {
    let new = NewAgent {
        name: name(id),
        code: CODE,
        text: text.into(),
    };
    Command::MakeAgent { boundary, new }
}

pub(crate) fn limit(id: BoundaryId, limits: Limits) -> Command {
    let change = BoundaryChange::Limit(limits);
    Command::Boundary { id, change }
}

pub(crate) fn unlock(at: BoundaryId, door: Door) -> Command {
    let lock = Lock::Open;
    Command::Boundary {
        id: at,
        change: BoundaryChange::Lock { door, lock },
    }
}

/// An effect that makes a helper right inside its maker.
pub(crate) fn helper(id: u64) -> Effect {
    Effect::Make {
        within: Within::Itself,
        new: NewAgent {
            name: name(id),
            code: CODE,
            text: b"help".to_vec(),
        },
    }
}

impl World {
    /// Someone outside wants this done, under an id that wasn't used yet.
    pub(crate) fn command(&mut self, command: Command) -> Result<(), Refusal> {
        self.apply(self.commanded(command))
    }

    pub(crate) fn commanded(&self, command: Command) -> Record {
        // Tests choose small numbers by themselves.
        let request = (1_000_000..u64::MAX)
            .map(|nonce| request(self, nonce))
            .find(|it| !self.state.contains_key(&Key::Request(it.caller, it.id)));
        Record::Outside {
            request: request.expect("numbers don't run out"),
            command,
        }
    }

    pub(crate) fn change(&mut self, agent: AgentRef, change: AgentChange) -> Result<(), Refusal> {
        self.command(Command::Agent { agent, change })
    }

    /// Makes an agent in `HOME` with a first message.
    pub(crate) fn with_agent(mut self, id: u64, text: &str) -> Self {
        self.command(make(id, HOME, text)).unwrap();
        self
    }

    pub(crate) fn with_message(mut self, id: u64, text: &str) -> Self {
        let boundary = self.by_id(id).boundary;
        self.command(to(boundary, id, text.into())).unwrap();
        self
    }
}
