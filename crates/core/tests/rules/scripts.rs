//! Worlds with boundaries and agents in them, for the scripts that run there.

use colossal_core::{
    AgentId, Caller, CodeVersion, Digest, Limits, Money, NewAgent, Record, Request, RequestId,
};

use crate::world::World;

pub(crate) use colossal_core::testing::scripts::{
    HOME, ROOM, Script, TOP, booker, call, picky, racer, talker, thinker,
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
