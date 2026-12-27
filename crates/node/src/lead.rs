//! What a machine has while it leads: the records on their way through the log, the reads that wait
//! for a majority, and the work.

use std::collections::VecDeque;
use std::mem;

use colossal_core::{Record, Rows, Time};
use colossal_log::Replica;
use colossal_store::{OwnerCount, encode_record};

use crate::Result;
use crate::askers::Who;
use crate::copies::Sending;
use crate::work::Work;

/// New work is turned away when the records on their way take up more bytes than this.
const MAX_UNDER_WAY: usize = 32 << 20;

/// Who owns a partition can't change yet.
const OWNER: OwnerCount = OwnerCount(1);

/// The bytes of a record for the log. An agent's last step has to be applied to these rows before its
/// next one is encoded.
pub(crate) fn encode(rows: &dyn Rows, record: &Record, now: Time) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    encode_record(rows, (OWNER, now), record, &mut bytes)?;
    Ok(bytes)
}

pub(crate) struct Lead {
    pub(crate) term: u64,
    /// None until the first entry of the term is applied.
    pub(crate) work: Option<Work>,
    /// The copy of the state that goes to a machine whose log is too far behind.
    pub(crate) sending: Option<Sending>,
    /// Not in the log yet.
    queue: Vec<(Vec<u8>, Option<Who>)>,
    /// In the log, but not applied, by index.
    proposed: VecDeque<Proposed>,
    /// What the records in both add up to.
    bytes: usize,
    /// The reads that no round of the majority was begun for yet.
    reads: Vec<Who>,
    /// The others, with the token of their round.
    confirming: VecDeque<(u64, Who)>,
}

struct Proposed {
    index: u64,
    bytes: usize,
    who: Option<Who>,
}

impl Lead {
    pub(crate) fn new(term: u64) -> Self {
        Self {
            term,
            work: None,
            sending: None,
            queue: Vec::new(),
            proposed: VecDeque::new(),
            bytes: 0,
            reads: Vec::new(),
            confirming: VecDeque::new(),
        }
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.bytes >= MAX_UNDER_WAY
    }

    /// Whether no record is on its way.
    pub(crate) fn is_idle(&self) -> bool {
        self.queue.is_empty() && self.proposed.is_empty()
    }

    /// Takes a record as [`encode`] makes it.
    pub(crate) fn propose(&mut self, record: Vec<u8>, who: Option<Who>) {
        self.bytes += record.len();
        self.queue.push((record, who));
    }

    /// Puts everything that waits into the log. False if there was nothing, or if the lead is about
    /// to go to another machine, which stops the log.
    pub(crate) fn flush(&mut self, replica: &mut Replica) -> Result<bool> {
        if self.queue.is_empty() || replica.is_handing_over() {
            return Ok(false);
        }
        let (records, askers): (Vec<_>, Vec<_>) = mem::take(&mut self.queue).into_iter().unzip();
        let lengths: Vec<_> = records.iter().map(Vec::len).collect();
        let first = replica.propose_all(records)?;
        for ((index, bytes), who) in (first..).zip(lengths).zip(askers) {
            self.proposed.push_back(Proposed { index, bytes, who });
        }
        Ok(true)
    }

    /// The record of this entry is applied. Returns who waits for what came of it.
    pub(crate) fn applied(&mut self, index: u64) -> Option<Who> {
        let proposed = self.proposed.pop_front_if(|it| it.index == index)?;
        self.bytes -= proposed.bytes;
        proposed.who
    }

    pub(crate) fn read(&mut self, who: Who) {
        self.reads.push(who);
    }

    /// Begins a round of the majority for the reads that came since the last one. A leader that
    /// hasn't committed anything can't know yet what was committed before it. False if it began none.
    pub(crate) fn confirm_reads(&mut self, replica: &mut Replica, last: &mut u64) -> bool {
        if self.reads.is_empty() || !replica.can_serve() {
            return false;
        }
        *last += 1;
        replica.read_index(*last);
        let reads = mem::take(&mut self.reads).into_iter();
        self.confirming.extend(reads.map(|who| (*last, who)));
        true
    }

    /// The reads for which this machine is known to have led after they came.
    pub(crate) fn take_confirmed(&mut self, replica: &Replica) -> Vec<Who> {
        let confirmed = replica.confirmed_read();
        let count = self
            .confirming
            .partition_point(|(token, _)| *token <= confirmed);
        self.confirming.drain(..count).map(|(_, who)| who).collect()
    }

    /// Everyone who waits. The lead is lost, so nobody can say what comes of it.
    pub(crate) fn into_askers(self) -> impl Iterator<Item = Who> {
        let queued = self.queue.into_iter().filter_map(|(_, who)| who);
        let proposed = self.proposed.into_iter().filter_map(|it| it.who);
        let confirming = self.confirming.into_iter().map(|(_, who)| who);
        queued.chain(proposed).chain(self.reads).chain(confirming)
    }
}
