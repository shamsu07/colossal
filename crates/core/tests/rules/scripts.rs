//! Worlds with boundaries and agents in them, for the scripts that run there.

use colossal_core::{
    AgentChange, AgentId, AgentRef, Caller, CodeVersion, Command, Digest, Key, Limits, Money,
    NewAgent, Record, Refusal, Request, RequestId,
};

use crate::world::World;

pub(crate) use colossal_core::testing::scripts::{
    HOME, ROOM, Script, TOP, booker, call, done, picky, racer, talker, thinker,
};

/// A world with boundaries, where the limits are those of `HOME`.
pub(crate) fn world(script: Script, limits: Limits) -> World {
    let mut world = World::new(script);
    let boundaries = [
        (TOP, None, Limits::NONE),
        (HOME, Some(TOP), limits),
        (ROOM, Some(HOME), Limits::NONE),
    ];
    for (id, parent, limits) in boundaries {
        world
            .command(Command::MakeBoundary { id, parent, limits })
            .unwrap();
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

/// A message to agent 1.
pub(crate) fn message(request: Request, text: Vec<u8>) -> Record {
    let to = AgentId(1);
    Record::Outside {
        request,
        command: Command::Message { to, text },
    }
}

impl World {
    /// Someone outside wants this done, under an id that wasn't used yet.
    pub(crate) fn command(&mut self, command: Command) -> Result<(), Refusal> {
        self.apply(self.commanded(command))
    }

    pub(crate) fn commanded(&self, command: Command) -> Record {
        let request = (0..u64::MAX)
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
    pub(crate) fn with_agent(mut self, id: u128, text: &str) -> Self {
        let new = NewAgent {
            id: AgentId(id),
            boundary: HOME,
            code: CodeVersion(1),
            text: text.into(),
        };
        self.command(Command::MakeAgent(new)).unwrap();
        self
    }

    pub(crate) fn with_message(mut self, id: u128, text: &str) -> Self {
        let (to, text) = (AgentId(id), text.into());
        self.command(Command::Message { to, text }).unwrap();
        self
    }
}
