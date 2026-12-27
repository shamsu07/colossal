//! What a test and its machines say to each other, over a socket for each machine.

use std::io::{self, Read, Write};

use colossal_core::{Build, Money, Name};
use colossal_gateway::Key;
use colossal_node::Submission;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// The number comes back in the [`Report`].
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Order {
    pub(crate) number: u64,
    pub(crate) wish: Wish,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Wish {
    Submit(Box<Submission>),
    /// Which records made the outermost boundary's boundaries with these names.
    FindBoundaries(Vec<Name>),
    /// The hash of the text of the outermost boundary's program that this record added.
    HashProgram(u64),
    /// Whether the outermost boundary's program loads.
    Prepare(String),
    /// What these agents of the outermost boundary have in their list of this name.
    ReadLists {
        agents: Vec<Name>,
        list: Name,
    },
    /// What these agents of the outermost boundary have spent, and what is set aside for them.
    ReadMoney(Vec<Name>),
    /// A key for the outermost boundary's tools, to be sealed.
    Seal {
        name: Name,
        key: Key,
    },
    /// To leave, which nobody answers.
    Leave,
    /// All rows of this agent of the outermost boundary, for whoever looks into a failure.
    Describe(Name),
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Report {
    pub(crate) number: u64,
    pub(crate) outcome: Outcome,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Outcome {
    /// In this record.
    Accepted(u64),
    Refused(String),
    Money(Vec<(Money, Money)>),
    Description(String),
    Sealed(Vec<u8>),
    /// Busy, or without a leader. The wish may have come true all the same.
    AskAgain,
    /// There is no room on the disks.
    Full,
    Boundaries(Vec<Option<u64>>),
    Hash(Option<[u8; 32]>),
    Prepared(Build),
    Lists(Vec<Vec<String>>),
}

pub(crate) fn send(socket: &mut impl Write, message: &impl Serialize) -> io::Result<()> {
    let bytes = postcard::to_allocvec(message).map_err(io::Error::other)?;
    let length = u32::try_from(bytes.len()).map_err(io::Error::other)?;
    socket.write_all(&length.to_le_bytes())?;
    socket.write_all(&bytes)
}

pub(crate) fn receive<T: DeserializeOwned>(socket: &mut impl Read) -> io::Result<T> {
    let mut length = [0; 4];
    socket.read_exact(&mut length)?;
    let mut bytes = vec![0; usize::try_from(u32::from_le_bytes(length)).unwrap()];
    socket.read_exact(&mut bytes)?;
    postcard::from_bytes(&bytes).map_err(io::Error::other)
}
