//! A machine that begins with an empty directory.
//!
//! It may be new, or its disk died and it forgot what it once promised: that it has a record, and
//! whom it voted for. The others still count on that. If it took part at once, it could help someone
//! lead who lacks saved records. Nobody can tell the two apart, so both do the same, much like a
//! machine that recovers in Viewstamped Replication:
//!
//! 1. It asks all others twice, and stays out of Raft until each has answered both. A leader can still
//!    save a record by counting an old promise of this machine, after others have said how far they
//!    are. Whoever hears the first question counts on nothing from before any more. So once all have
//!    answered it, whatever was saved with an old promise is on the disk of another machine, too, and
//!    only what they say to the second question counts.
//! 2. From then on it only follows, in no earlier term than theirs, until its own disk has the term, and
//!    a log that ends no earlier than the furthest of theirs. It needn't know that all of that is
//!    saved. Only a leader could tell it, and if there is none, it may be the one that has to lead.
//!
//! While it only follows it calls no election. But it votes, in a later term than any that it was told,
//! for a candidate whose log ends no earlier than the furthest that it was told. What was saved with an
//! old promise of this machine is in that log, too.
//! Without this, nobody could lead if the leader stops meanwhile, as at every upgrade. Before all have
//! answered there is nothing to compare with, so the machine can't vote yet.
//!
//! Each journal has a number of its own, which tells the lives of a machine's disk apart. Once a
//! machine was asked by a new life of another, it hears nothing more from those before. The other way
//! round there is nothing to tell apart: what was sent to an earlier life ends with its connection.
//! Whoever changes how machines are connected has to keep that so.
//!
//! All others have to be whole. If two forgot, what only they had is gone, and a person has to
//! decide. Only if nobody has a record or ever knew a leader is it a new cluster, and it begins when
//! all machines are there.
//!
//! A file says that a machine isn't whole. It is there before the journal is, and goes last. So a
//! machine that stops on the way keeps what it has, since the others may count on that by now, and
//! asks again.

use std::collections::BTreeMap;
use std::path::Path;

use colossal_log::Mark;
use serde::{Deserialize, Serialize};

use crate::Result;
use crate::ids::NodeId;

/// The end of a log. The later one has every saved record that the earlier one has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct End {
    pub(crate) term: u64,
    pub(crate) index: u64,
}

impl From<End> for (u64, u64) {
    fn from(End { term, index }: End) -> Self {
        (term, index)
    }
}

impl From<(u64, u64)> for End {
    fn from((term, index): (u64, u64)) -> Self {
        Self { term, index }
    }
}

/// One life of a machine's disk, by its journal's number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Life(pub(crate) u128);

/// The lives of the other machines' disks that asked since this machine started, the last one last.
#[derive(Default)]
pub(crate) struct Lives(BTreeMap<NodeId, Vec<Life>>);

pub(crate) enum Asks {
    First,
    Again,
    /// Another life has asked since.
    Late,
}

impl Lives {
    /// Of one machine. A late question is no older than that.
    const MOST: usize = 8;

    pub(crate) fn ask(&mut self, machine: NodeId, life: Life) -> Asks {
        let lives = self.0.entry(machine).or_default();
        if lives.last() == Some(&life) {
            return Asks::Again;
        }
        if lives.contains(&life) {
            return Asks::Late;
        }
        if lives.len() == Self::MOST {
            lives.remove(0);
        }
        lives.push(life);
        Asks::First
    }

    pub(crate) fn is_over(&self, machine: NodeId, life: Life) -> bool {
        let lives = self.0.get(&machine);
        lives.is_some_and(|lives| lives.last() != Some(&life))
    }
}

/// Which of its two questions a machine asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Round {
    /// Whoever hears it counts on nothing any more that an earlier life has promised.
    First,
    /// All others have heard the first one, so what they say counts.
    Second,
}

/// What a machine says of its [`Standing`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Stage {
    Whole,
    Asking,
    Filling,
}

/// How far a machine is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Place {
    pub(crate) stage: Stage,
    pub(crate) term: u64,
    pub(crate) last: End,
}

impl Place {
    /// Whether the machine knows of nothing that ever happened.
    pub(crate) fn is_blank(&self) -> bool {
        self.term == 0 && self.last == End::default()
    }
}

/// Whether a machine knows what it promised.
#[derive(Debug)]
pub(crate) enum Standing {
    Whole,
    /// It waits for the others to answer this question. These have.
    Asking(Round, BTreeMap<NodeId, Place>),
    /// It follows until its log reaches through here.
    Filling(End),
    /// It does. Now so many of the journal's batches have to become durable. They hold the last of that,
    /// and the term and the vote that the others' answers gave it.
    Filled(u64),
}

/// Why a machine that began with an empty directory doesn't take part in everything yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Waiting {
    /// These machines haven't said yet how far they are.
    Silent(Vec<NodeId>),
    /// These have lost their files too, or never had any, while others have records. A person has
    /// to go on from a backup, which can be of a machine that is left.
    Lost(Vec<NodeId>),
    /// These are being filled themselves. Once they are whole, this one can be.
    Behind(Vec<NodeId>),
    /// The others send what it lacks.
    Filling,
}

impl Standing {
    pub(crate) fn stage(&self) -> Stage {
        match self {
            Self::Whole => Stage::Whole,
            Self::Asking(..) => Stage::Asking,
            Self::Filling(_) | Self::Filled(_) => Stage::Filling,
        }
    }

    /// An answer to the first question says nothing about the second.
    pub(crate) fn answered(&mut self, from: NodeId, round: Round, place: Place) {
        if let Self::Asking(asks, places) = self
            && *asks == round
        {
            places.insert(from, place);
        }
    }

    pub(crate) fn is_known_to(&self, others: usize) -> bool {
        matches!(self, Self::Asking(Round::First, places) if places.len() == others)
    }

    /// The highest term and the furthest end of the others, once that is known and enough.
    pub(crate) fn answers(&self, others: usize, own: Place) -> Option<(u64, End)> {
        let Self::Asking(Round::Second, places) = self else {
            return None;
        };
        let all = || places.values();
        let is_first_start = own.is_blank() && all().all(Place::is_blank);
        let is_enough = is_first_start || all().all(|it| it.stage == Stage::Whole);
        let term = all().map(|it| it.term).max().unwrap_or_default();
        let last = all().map(|it| it.last).max().unwrap_or_default();
        (places.len() == others && is_enough).then_some((term, last))
    }

    pub(crate) fn waits_for(&self, others: impl Iterator<Item = NodeId>) -> Option<Waiting> {
        match self {
            Self::Whole => None,
            Self::Filling(_) | Self::Filled(_) => Some(Waiting::Filling),
            Self::Asking(_, places) => {
                let (known, silent): (Vec<_>, Vec<_>) =
                    others.partition(|id| places.contains_key(id));
                if !silent.is_empty() {
                    return Some(Waiting::Silent(silent));
                }
                let (lost, rest): (Vec<_>, Vec<_>) = known
                    .into_iter()
                    .partition(|id| places[id].stage == Stage::Asking);
                if !lost.is_empty() {
                    return Some(Waiting::Lost(lost));
                }
                let behind = rest
                    .into_iter()
                    .filter(|id| places[id].stage == Stage::Filling);
                Some(Waiting::Behind(behind.collect()))
            }
        }
    }
}

/// Whether the machine of this directory hasn't got everything from the others yet. It can be asked
/// of one that is stopped.
pub fn is_new(directory: &Path) -> Result<bool> {
    Ok(Mark::of(directory).is_there()?)
}
