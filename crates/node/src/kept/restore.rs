//! Puts the state of a cluster that is gone into the directory of a machine of a new one.
//!
//! Every machine of the new cluster gets its own, without asking the others. So what is written there
//! depends on the copy alone, down to the number, term and time of the first record, or their logs
//! would differ.

use std::collections::BTreeSet;
use std::path::Path;

use colossal_core::{Digest, Name, Record, RecordNumber};
use colossal_log::{Journal, Saved, Write};
use colossal_store::{Outgoing, Received, Store, Whole};
use raft::eraftpb::{ConfState, Entry, HardState, SnapshotMetadata};

use super::fill::fill;
use super::{Kept, MEMORY};
use crate::lead::encode;
use crate::log::{GROUP, JOURNAL, extent};
use crate::newcomer::is_new;
use crate::{Error, NodeId, Result};

/// Fills `machine`, which is empty or isn't there, with what a backup holds, for the machine `id` of
/// `members`. All of them need the same backup, and none may start before it has got it. What is in
/// `machine` afterwards is returned: everything stands still, and `key` is that of the
/// [first person](colossal_core::Caller::FIRST).
///
/// No machine of the old cluster may reach the new ones, since its log can go on differently from the
/// same record. If this is interrupted, it can be done again.
pub fn restore(
    copy: &Path,
    machine: &Path,
    (id, members): (NodeId, &BTreeSet<NodeId>),
    (name, key): (Name, Digest),
) -> Result<Kept> {
    if is_new(copy)? {
        return Err(Error::NotWhole);
    }
    let mut kept = Kept::open(copy)?;
    let time = kept.time()?.ok_or(Error::Blank)?;
    let term = kept.term;
    let first = encode(kept.rows(), &Record::Restore { name, key }, time)?;
    let members: Vec<_> = members.iter().map(|id| id.raft()).collect();
    fill(machine, |inside| {
        let path = inside.join(JOURNAL);
        let (mut journal, _) = Journal::open_node(&path, id.raft(), 0, &members)?;
        let log = extent(journal.id(), &Saved::default());
        let mut store = Store::open(inside, log, MEMORY)?;
        let whole = pass(kept.pieces()?, &store)?;
        let RecordNumber(last) = whole.record();
        let start = SnapshotMetadata {
            conf_state: Some(ConfState::from((members, Vec::new()))),
            index: last,
            term,
        };
        let entry = Entry {
            index: last + 1,
            term,
            data: first,
            ..Entry::default()
        };
        let state = HardState {
            term,
            vote: 0,
            commit: entry.index,
        };
        let entries = Write::Entries(vec![entry]);
        journal.write(
            GROUP,
            vec![Write::Install(start), entries, Write::State(state)],
        )?;
        journal.sync()?;
        store.replace(whole)?;
        drop((journal, store));
        Kept::open(inside)
    })
}

fn pass(pieces: Outgoing, store: &Store) -> Result<Whole> {
    let mut incoming = store.receive()?;
    for piece in pieces {
        match incoming.take(&piece?)? {
            Received::Part(more) => incoming = *more,
            Received::Whole(whole) => return Ok(whole),
        }
    }
    unreachable!("the last piece says that it is the last")
}
