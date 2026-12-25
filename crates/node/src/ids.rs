//! Names of machines and of what runs on them.

use colossal_core::GatewayId;
use serde::{Deserialize, Serialize};

/// A machine of the cluster. 0 is none.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct NodeId(pub u16);

impl NodeId {
    /// The machine that this gateway was started on.
    pub fn of(gateway: GatewayId) -> Self {
        Self(u16::try_from(gateway.0 >> 48).expect("16 bits are left"))
    }

    /// A gateway on this machine. The random number tells its starts apart.
    pub(crate) fn gateway(self, random: u64) -> GatewayId {
        GatewayId(u64::from(self.0) << 48 | random >> 16)
    }

    /// As Raft knows it.
    pub(crate) fn raft(self) -> u64 {
        self.0.into()
    }

    pub(crate) fn from_raft(id: u64) -> Option<Self> {
        u16::try_from(id).ok().filter(|id| *id != 0).map(Self)
    }
}

/// The caller's name for someone who waits for an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Asker(pub u64);
