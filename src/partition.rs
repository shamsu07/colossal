//! How agents are spread over Raft groups (L3), and what the groups send each other. No I/O.
//!
//! An agent's partition is the top bits of a fixed hash of its id, so every node places it alike.

mod channels;

pub(crate) use channels::{Admission, ChannelRecord, Channels};

use crate::agent::{AgentId, Handle, TenantId};

/// The agents whose ids hash to `prefix` in their top `depth` bits: one Raft group's share.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Partition {
    pub(crate) depth: u8,
    pub(crate) prefix: u64,
}

impl Partition {
    /// The one partition of depth 0, which holds every agent.
    pub const ALL: Self = Self {
        depth: 0,
        prefix: 0,
    };

    /// The partition that holds `agent` among the `2^depth` of that depth.
    pub fn of(agent: AgentId, depth: u8) -> Self {
        let shift = 64_u32.saturating_sub(depth.into());
        Self {
            depth,
            prefix: hash(agent).checked_shr(shift).unwrap_or(0),
        }
    }

    /// Every partition of depth `depth`.
    pub fn all(depth: u8) -> impl Iterator<Item = Self> {
        let shift = 64_u32.saturating_sub(depth.into());
        let last = u64::MAX.checked_shr(shift).unwrap_or(0);
        (0..=last).map(move |prefix| Self { depth, prefix })
    }

    pub fn holds(self, agent: AgentId) -> bool {
        Self::of(agent, self.depth) == self
    }
}

/// The finalizer of `SplitMix64`. It is fixed, so every node and version places an agent alike, and it
/// spreads consecutive ids.
fn hash(agent: AgentId) -> u64 {
    let mut hash = agent.0;
    hash = (hash ^ (hash >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    hash = (hash ^ (hash >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    hash ^ (hash >> 31)
}

/// What one partition sends another. The caller carries it to the serving leader of `to` (see
/// [`Runtime::deliver`](crate::Runtime::deliver)), and may lose or repeat it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mail {
    /// The `seq`th message `from` has sent `to`, for `agent`.
    Message {
        from: Partition,
        to: Partition,
        seq: u64,
        agent: AgentId,
        letter: Letter,
    },
    /// `from` has taken the messages `to` sent it, through the `through`th, and has had the room
    /// for each tenant in `rooms` since.
    Ack {
        from: Partition,
        to: Partition,
        through: u64,
        rooms: Vec<(TenantId, u64)>,
    },
    /// `from` holds messages for agents of `tenants` until `to` says it has room for them.
    Blocked {
        from: Partition,
        to: Partition,
        tenants: Vec<TenantId>,
    },
}

/// What a message between partitions carries to its agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Letter {
    /// A message `sender` sent through its `handle`, which becomes an event if it is taken.
    Sent {
        sender: AgentId,
        handle: Handle,
        message: Vec<u8>,
    },
    /// A message the agent sent through its `handle`, which the partition of its target refused.
    Bounced { handle: Handle, message: Vec<u8> },
}

impl Mail {
    pub fn to(&self) -> Partition {
        match self {
            Self::Message { to, .. } | Self::Ack { to, .. } | Self::Blocked { to, .. } => *to,
        }
    }
}

impl Letter {
    pub(crate) fn message(&self) -> &[u8] {
        let (Self::Sent { message, .. } | Self::Bounced { message, .. }) = self;
        message
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partitions_split_consecutive_ids_evenly() {
        let mut agents = [0; 4];
        for id in 0..4000 {
            let partition = Partition::of(AgentId(id), 2);
            assert!(partition.holds(AgentId(id)));
            assert!(Partition::ALL.holds(AgentId(id)));
            assert!(Partition::all(2).any(|each| each == partition));
            agents[usize::try_from(partition.prefix).unwrap()] += 1;
        }
        assert!(
            agents.iter().all(|&count| (900..1100).contains(&count)),
            "{agents:?}"
        );
    }
}
