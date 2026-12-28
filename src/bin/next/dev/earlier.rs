//! Turns that an earlier start of `colossal dev` left open. Whoever wrote to the agent then still wants the
//! replies, but nobody waits for them any more.

use std::ops::Range;

use colossal_door::view::{Agent, Page, Turn, TurnState};

use crate::client::{Address, Client};
use crate::failure::{Kind, Result};

pub(super) struct Earlier {
    turns: Range<u64>,
}

impl Earlier {
    /// The open turn of an agent and those that its messages will begin, if there is any.
    pub(super) fn find(client: &Client, name: &str) -> Result<Self> {
        let agent = match client.get::<Agent>(&Address::new(["agents", name])) {
            Ok(agent) => agent,
            Err(failure) if failure.kind == Kind::Missing => return Ok(Self { turns: 0..0 }),
            Err(failure) => return Err(failure),
        };
        let last = turns(client, name)?.into_iter().next();
        let is_open = last.is_some_and(|turn| matches!(turn.state, TurnState::Open { .. }));
        let first = agent.turn + u64::from(!is_open);
        Ok(Self {
            turns: first..agent.turn + u64::from(agent.inbox) + 1,
        })
    }

    /// Those that have ended by now, each of them once and in their order.
    pub(super) fn take_ended(&mut self, client: &Client, name: &str) -> Result<Vec<Turn>> {
        if self.turns.is_empty() {
            return Ok(Vec::new());
        }
        let mut ended = turns(client, name)?;
        ended.retain(|turn| {
            self.turns.contains(&turn.turn) && !matches!(turn.state, TurnState::Open { .. })
        });
        ended.reverse();
        if let Some(last) = ended.last() {
            self.turns = last.turn + 1..self.turns.end;
        }
        Ok(ended)
    }
}

/// The last one first.
fn turns(client: &Client, name: &str) -> Result<Vec<Turn>> {
    let turns: Page<Turn> = client.get(&Address::new(["agents", name, "turns"]))?;
    Ok(turns.items)
}
