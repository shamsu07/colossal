//! What models say, on its way to people at other machines. One machine makes a call, and whoever
//! listens to it may have come in through the door of any. So each tells the others now and then whom
//! its people follow, and gets the pieces of those agents' calls. Any of it may be lost: people hear
//! that something is missing.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use colossal_core::AgentRef;
use colossal_door::Process;
use colossal_gateway::Piece;
use colossal_node::NodeId;
use serde::{Deserialize, Serialize};

/// How often a machine says it again.
pub(super) const AGAIN: Duration = Duration::from_secs(1);
/// How long the others believe it.
const VALID: Duration = Duration::from_secs(4);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Live {
    /// The sender's people follow these agents.
    Follow(Vec<AgentRef>),
    /// Of the answer to a call that the sender makes.
    Piece(Piece),
}

/// Whom the people of other machines follow.
#[derive(Default)]
pub(super) struct Elsewhere(BTreeMap<NodeId, HashMap<AgentRef, Instant>>);

impl Elsewhere {
    pub(super) fn follow(&mut self, machine: NodeId, agents: Vec<AgentRef>, now: Instant) {
        let own = self.0.entry(machine).or_default();
        for agent in agents {
            // Its door has no room for more people.
            if own.len() < Process::ASKS || own.contains_key(&agent) {
                own.insert(agent, now + VALID);
            }
        }
    }

    pub(super) fn forget_old(&mut self, now: Instant) {
        for own in self.0.values_mut() {
            own.retain(|_, end| *end > now);
        }
    }

    /// The machines whose people follow this agent.
    pub(super) fn of(&self, agent: AgentRef) -> impl Iterator<Item = NodeId> {
        let machines = self.0.iter();
        let machines = machines.filter(move |(_, own)| own.contains_key(&agent));
        machines.map(|(machine, _)| *machine)
    }
}

#[cfg(test)]
mod tests {
    use colossal_core::{AgentId, RecordNumber};

    use super::*;

    fn agent(number: usize) -> AgentRef {
        AgentRef {
            id: AgentId(number as u128),
            birth: RecordNumber(1),
        }
    }

    #[test]
    fn a_machine_gets_pieces_only_as_long_as_it_says_that_someone_listens() {
        let mut elsewhere = Elsewhere::default();
        let now = Instant::now();
        elsewhere.follow(NodeId(2), vec![agent(1), agent(2)], now);
        elsewhere.follow(NodeId(3), vec![agent(1)], now);
        assert!(elsewhere.of(agent(1)).eq([NodeId(2), NodeId(3)]));
        assert!(elsewhere.of(agent(2)).eq([NodeId(2)]));
        elsewhere.follow(NodeId(2), vec![agent(1)], now + AGAIN);
        elsewhere.forget_old(now + VALID);
        assert!(elsewhere.of(agent(1)).eq([NodeId(2)]));
        assert!(elsewhere.of(agent(2)).next().is_none());
    }

    #[test]
    fn a_machine_that_follows_everyone_takes_only_so_much_room() {
        let mut elsewhere = Elsewhere::default();
        let all = (0..Process::ASKS + 10).map(agent).collect();
        elsewhere.follow(NodeId(2), all, Instant::now());
        assert_eq!(elsewhere.0[&NodeId(2)].len(), Process::ASKS);
    }
}
