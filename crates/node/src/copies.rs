//! Copies of the state for a machine that lacks records which the log no longer has.
//!
//! The leader sends one copy at a time, piece by piece, each when the last has arrived. When the
//! other machine has all of it, Raft's snapshot follows, which says where the log goes on. Only then
//! does the copy take the place of the old state.

use std::mem;

use colossal_core::RecordNumber;
use colossal_store::{Incoming, Outgoing, Received, Whole};
use raft::eraftpb;

use crate::ids::NodeId;
use crate::message::{Message, Word};

/// After so many ticks without an answer, the last message goes again.
const REPEAT: u64 = 10;

/// After so many ticks without progress, the copy is given up. Raft asks for another when the
/// machine is back.
const PATIENCE: u64 = 100;

/// A copy on its way to another machine.
pub(crate) struct Sending {
    /// Tells it from others that this machine sends or sent.
    pub(crate) number: u64,
    pub(crate) to: NodeId,
    pub(crate) record: RecordNumber,
    /// How many pieces the machine has.
    pieces: u64,
    /// Goes out when the machine has the copy.
    snapshot: eraftpb::Message,
    state: Going,
    /// The tick of the last progress.
    moved: u64,
}

enum Going {
    /// The next piece is being read.
    Reading,
    /// A piece is on its way.
    Piece(Vec<u8>, Box<Outgoing>),
    /// The machine has all of it, and may not have the snapshot.
    Whole,
}

/// What to do next for a copy on its way.
pub(crate) enum Next {
    Nothing,
    Read(Box<Outgoing>),
    Tell(Message),
    /// The machine's log goes on after the copy.
    Arrived,
    /// The machine doesn't answer, or has lost what it had.
    GiveUp,
}

impl Sending {
    /// Raft's snapshot has to be of the copy's record. The first piece has to be read next.
    pub(crate) fn new(number: u64, to: NodeId, snapshot: eraftpb::Message, tick: u64) -> Self {
        Self {
            number,
            to,
            record: RecordNumber(snapshot.get_snapshot().get_metadata().index),
            pieces: 0,
            snapshot,
            state: Going::Reading,
            moved: tick,
        }
    }

    /// The next piece is read. None if there are no more.
    pub(crate) fn read(&mut self, piece: Option<(Box<Outgoing>, Vec<u8>)>, tick: u64) -> Next {
        self.moved = tick;
        self.state = match piece {
            Some((rest, bytes)) => Going::Piece(bytes, rest),
            None => Going::Whole,
        };
        self.message()
    }

    /// The machine says that it has the first `pieces` of this copy.
    pub(crate) fn has(&mut self, pieces: u64, tick: u64) -> Next {
        if pieces == 0 && self.pieces > 0 {
            return Next::GiveUp;
        }
        if pieces != self.pieces + 1 {
            return Next::Nothing;
        }
        match mem::replace(&mut self.state, Going::Reading) {
            Going::Piece(_, rest) => {
                self.moved = tick;
                self.pieces = pieces;
                Next::Read(rest)
            }
            state @ (Going::Reading | Going::Whole) => {
                self.state = state;
                Next::Nothing
            }
        }
    }

    /// Called at each tick, with the last entry that the machine is known to have.
    pub(crate) fn tick(&self, tick: u64, matched: u64) -> Next {
        let still = tick - self.moved;
        if matched >= self.record.0 {
            Next::Arrived
        } else if matches!(self.state, Going::Reading) {
            // The disk may take as long as it does.
            Next::Nothing
        } else if still >= PATIENCE {
            Next::GiveUp
        } else if still.is_multiple_of(REPEAT) {
            self.message()
        } else {
            Next::Nothing
        }
    }

    fn message(&self) -> Next {
        let word = match &self.state {
            Going::Reading => return Next::Nothing,
            Going::Piece(bytes, _) => Word::Piece {
                record: self.record,
                place: self.pieces,
                bytes: bytes.clone(),
            },
            Going::Whole => Word::Raft(Box::new(self.snapshot.clone())),
        };
        Next::Tell(Message(word))
    }
}

/// A copy that comes in.
#[derive(Default)]
pub(crate) enum Coming {
    #[default]
    None,
    /// It has so many pieces, and the next may come.
    Part(RecordNumber, u64, Box<Incoming>),
    /// This piece is being written.
    Writing(RecordNumber, u64),
    /// Whole after so many pieces. It waits for Raft's snapshot, and then for the log on disk to
    /// start after its record.
    Whole(Whole, u64),
}

/// What to do with a piece.
pub(crate) enum Piece {
    /// Write it, as the first of a new copy.
    First,
    /// Write it behind the others.
    Next(Box<Incoming>),
    /// Say that so many are here already.
    Has(u64),
    /// Another is being written. It comes again.
    Ignore,
}

impl Coming {
    /// Makes room for the piece with this place if it is the one that is missing, which has to be
    /// written then.
    pub(crate) fn take(&mut self, record: RecordNumber, place: u64) -> Piece {
        let has = match self {
            Self::Part(own, has, _) if *own == record => *has,
            Self::Whole(whole, has) if whole.record() == record => *has,
            Self::Writing(..) => return Piece::Ignore,
            Self::None | Self::Part(..) | Self::Whole(..) => 0,
        };
        if place != has || matches!(self, Self::Whole(..)) && has > 0 {
            return Piece::Has(has);
        }
        match mem::replace(self, Self::Writing(record, place)) {
            Self::Part(_, _, incoming) if has > 0 => Piece::Next(incoming),
            // What is here of another copy is of no use any more.
            Self::Part(..) | Self::None | Self::Writing(..) | Self::Whole(..) => Piece::First,
        }
    }

    /// The piece is written. Returns the copy's record and how many pieces of it are here.
    pub(crate) fn written(&mut self, received: Received) -> Option<(RecordNumber, u64)> {
        let Self::Writing(record, place) = *self else {
            return None;
        };
        let has = place + 1;
        *self = match received {
            Received::Part(incoming) => Self::Part(record, has, incoming),
            Received::Whole(whole) => Self::Whole(whole, has),
        };
        Some((record, has))
    }

    /// The piece was none, so the copy has to come again.
    pub(crate) fn spoiled(&mut self) {
        *self = Self::None;
    }

    /// Whether the state through this record is here, for Raft's snapshot of it.
    pub(crate) fn is_whole(&self, record: u64) -> bool {
        matches!(self, Self::Whole(whole, _) if whole.record().0 == record)
    }

    pub(crate) fn take_whole(&mut self) -> Option<Whole> {
        match mem::take(self) {
            Self::Whole(whole, _) => Some(whole),
            other => {
                *self = other;
                None
            }
        }
    }
}
