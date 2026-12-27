//! Names, and the ids that are made of them. People and agents name what they make, and the core works
//! out its id.
//!
//! The hash has a key that nobody outside knows, so nobody can look for a name whose id is that of
//! another's agent. Two names can still meet by chance. So each agent keeps its name, and whoever asks
//! for it by name compares.

use std::io;

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::boundary::{Boundary, Prefix};
use crate::ids::{AgentId, AgentRef, BoundaryId, Name, Place, RecordNumber};
use crate::key::{Key, Part, Section};
use crate::limits;
use crate::rows::{Rows, damaged, read, read_known};
use crate::state;
use crate::tree;

/// Drawn at random by whoever begins, and never changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HashKey(pub [u8; 32]);

impl AgentId {
    /// Whose agent it is, or 0 where that is nobody's.
    pub fn prefix(self) -> Prefix {
        let number = |low: u32| {
            let bits = self.0 >> low & u128::from(u32::MAX);
            u32::try_from(bits).expect("only 32 bits are left")
        };
        Prefix {
            client: number(96),
            customer: number(64),
        }
    }
}

impl Prefix {
    /// The first and the last id that begin like this, whatever stands where it has no number.
    pub(crate) fn ids(self) -> (AgentId, AgentId) {
        let any = match self {
            Self { client: 0, .. } => u128::MAX,
            Self { customer: 0, .. } => u128::MAX >> 32,
            Self { .. } => u128::MAX >> 64,
        };
        let first = u128::from(self.client) << 96 | u128::from(self.customer) << 64;
        (AgentId(first), AgentId(first | any))
    }
}

/// The low bits of an id in which a helper differs from its maker. Those above are the client, the
/// customer and the family.
const HELPER: u128 = (1 << 40) - 1;

impl HashKey {
    /// With this one there are only eight hashes, so that tests see names meet.
    #[cfg(feature = "testing")]
    pub const WEAK: Self = Self([0; 32]);

    pub(crate) fn of(rows: &dyn Rows) -> io::Result<Self> {
        read_known(rows, &Key::HashKey)
    }

    /// The id of the agent with this name in a boundary.
    pub(crate) fn agent(self, boundary: BoundaryId, prefix: Prefix, name: &Name) -> AgentId {
        let (AgentId(first), _) = prefix.ids();
        let hash = self.hash(Place::Boundary(boundary), name);
        AgentId(first | u128::from(hash))
    }

    /// The ids that a helper with this name may have, the best one first.
    pub(crate) fn helper(self, maker: AgentRef, name: &Name) -> impl Iterator<Item = AgentId> {
        let family = maker.id.0 & !HELPER;
        let hash = u128::from(self.hash(Place::Agent(maker), name));
        (0..=HELPER).map(move |next| AgentId(family | (hash + next) & HELPER))
    }

    /// The number of the client or customer that a boundary is for. It is spread evenly, since the
    /// first bits of an id choose the partition.
    pub(crate) fn number(self, boundary: BoundaryId) -> u32 {
        // Nothing else has an empty name.
        let hash = self.hash(Place::Boundary(boundary), &Name::default());
        u32::try_from(hash >> 32).expect("32 bits are left").max(1)
    }

    fn hash(self, namer: Place, name: &Name) -> u64 {
        let mut hasher = Sha256::new_with_prefix(self.0);
        match namer {
            Place::Boundary(id) => {
                hasher.update([0]);
                hasher.update(id.0.to_be_bytes());
            }
            Place::Agent(agent) => {
                hasher.update([1]);
                hasher.update(agent.id.0.to_be_bytes());
            }
        }
        hasher.update(name.0.as_bytes());
        let hash: [u8; 32] = hasher.finalize().into();
        let (first, _) = hash.split_first_chunk().expect("8 of 32 bytes");
        let hash = u64::from_be_bytes(*first);
        #[cfg(feature = "testing")]
        if self == Self::WEAK {
            return hash % 8;
        }
        hash
    }
}

impl Name {
    /// Whether an agent, a boundary or a program can have it.
    pub(crate) fn is_proper(&self) -> bool {
        (1..=limits::NAME).contains(&self.0.len())
    }
}

/// Who lives where the agent with some name does or would.
pub(crate) enum Resident {
    Nobody(AgentId),
    TheAgent(AgentRef),
    /// Its name has the same hash.
    Another,
}

/// Looks for the agent that someone outside gave this name in a boundary.
pub(crate) fn resident(
    rows: &dyn Rows,
    boundary: BoundaryId,
    prefix: Prefix,
    name: &Name,
) -> io::Result<Resident> {
    let id = HashKey::of(rows)?.agent(boundary, prefix, name);
    let Some(agent) = find_address(rows, id)? else {
        return Ok(Resident::Nobody(id));
    };
    let head = state::agent(rows, agent)?;
    if head.maker.is_none() && head.boundary == boundary && head.name == *name {
        return Ok(Resident::TheAgent(agent));
    }
    Ok(Resident::Another)
}

/// The living agent that someone outside gave this name in a boundary.
pub fn find_agent(
    rows: &dyn Rows,
    boundary: BoundaryId,
    name: &Name,
) -> io::Result<Option<AgentRef>> {
    let Some(head) = read::<Boundary>(rows, &Key::Boundary(boundary, Section::Head))? else {
        return Ok(None);
    };
    match resident(rows, boundary, head.prefix, name)? {
        Resident::TheAgent(agent) => Ok(Some(agent)),
        Resident::Nobody(_) | Resident::Another => Ok(None),
    }
}

/// The boundary that someone outside made with this name in another.
pub fn find_boundary(
    rows: &dyn Rows,
    parent: BoundaryId,
    name: &Name,
) -> io::Result<Option<BoundaryId>> {
    read(
        rows,
        &Key::Boundary(parent, Section::Boundary(name.clone())),
    )
}

/// The name of a place behind those of everything around it, from the outside in, or None if it is
/// gone. The outermost boundary has no name.
pub fn path(rows: &dyn Rows, place: Place) -> io::Result<Option<Vec<Name>>> {
    if rows.get(&place.head())?.is_none() {
        return Ok(None);
    }
    let levels = tree::levels(rows, place)?;
    let names = levels.iter().rev().map(|(_, head)| head.name().clone());
    Ok(Some(names.skip(1).collect()))
}

/// The living agent with this address.
pub(crate) fn find_address(rows: &dyn Rows, id: AgentId) -> io::Result<Option<AgentRef>> {
    let birth: Option<RecordNumber> = read(rows, &Key::Address(id))?;
    Ok(birth.map(|birth| AgentRef { id, birth }))
}

/// What an agent made with this name and hasn't ended.
pub fn find_helper(rows: &dyn Rows, maker: AgentRef, name: &Name) -> io::Result<Option<AgentRef>> {
    read(rows, &Key::Agent(maker, Part::Helper(name.clone())))
}

/// An id for a new helper with this name. Its maker can't do anything about ids that are taken.
pub(crate) fn free_id(rows: &dyn Rows, maker: AgentRef, name: &Name) -> io::Result<AgentId> {
    for id in HashKey::of(rows)?.helper(maker, name) {
        if rows.get(&Key::Address(id))?.is_none() {
            return Ok(id);
        }
    }
    Err(damaged("a family without a free id"))
}
