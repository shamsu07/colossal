//! Boundaries: where they are, and whether what is inside may go on.

use serde::{Deserialize, Serialize};

use crate::budget::{Budget, Limits};
use crate::ids::{AgentRef, BoundaryId, Name, Time};
use crate::walls::Lock;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Boundary {
    /// What its maker or the people around it call it. The outermost has none.
    pub name: Name,
    /// The nearest boundary around it. None for the outermost.
    pub parent: Option<BoundaryId>,
    /// The agent that made it, if one did. It is inside that agent.
    pub maker: Option<AgentRef>,
    pub life: Life,
    /// [`Door::Among`].
    ///
    /// [`Door::Among`]: crate::Door::Among
    pub among: Lock,
    pub privacy: Privacy,
    /// Whether people at home here may bring tools of their own.
    pub own_tools: Lock,
    /// How many living agents inside run a program from around it. Nobody else brings code into a
    /// private boundary, so there it is 0.
    pub borrowers: u64,
    /// How many are directly inside: boundaries, and agents until their rows are gone.
    pub members: u64,
    pub prefix: Prefix,
    pub budget: Budget,
}

/// Whether what is inside may go on. It has to be `Running` at every level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Life {
    Running,
    Paused,
    /// It is being deleted. The rows of its agents are kept until this time.
    Ending {
        keep: Time,
    },
}

/// What those above may do inside. Limiting, pausing and deleting it is always theirs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Privacy {
    /// Whatever they may do in their own.
    Shared,
    Private,
    /// Read it, once they have said that they look.
    Shown,
}

/// How the ids of a boundary's agents begin: with the numbers of a client and of a customer. 0 is none.
/// The first boundary that people make on a way into the tree is a client's, the second a customer's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Prefix {
    pub client: u32,
    pub customer: u32,
}

impl Prefix {
    pub const NONE: Self = Self {
        client: 0,
        customer: 0,
    };

    /// That of a boundary inside, to which `number` belongs if one is missing.
    pub(crate) fn inside(self, number: u32) -> Self {
        match self {
            Self { client: 0, .. } => Self {
                client: number,
                ..self
            },
            Self { customer: 0, .. } => Self {
                customer: number,
                ..self
            },
            Self { .. } => self,
        }
    }
}

impl Boundary {
    /// One that people make.
    pub(crate) fn new(
        parent: Option<BoundaryId>,
        name: Name,
        prefix: Prefix,
        limits: Limits,
    ) -> Self {
        Self {
            name,
            parent,
            maker: None,
            life: Life::Running,
            among: Lock::Shut,
            privacy: Privacy::Shared,
            own_tools: Lock::Shut,
            borrowers: 0,
            members: 0,
            prefix,
            budget: Budget::new(limits),
        }
    }
}
