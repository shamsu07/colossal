//! TCP snapshots carry Raft metadata followed by ordered store rows.
//! One transfer per direction shares the loop with normal traffic.

use std::mem;
use std::time::{Duration, Instant};

use raft::eraftpb::{Message, MessageType};

use super::auth::Principal;
use super::{Node, Request};
use crate::agent::{MAX_STATE, PAIR_OVERHEAD, pair_footprint};
use crate::record::{self, MAX_SNAPSHOT, Reader};
use crate::store::{Rows, Stage};
use crate::{AgentId, Error, Partition, Result};

// Kind 8 stays unused, so that a peer which sends whole images is refused.
pub(super) const BLOCK: u8 = 9;
const BEGIN: u8 = 0;
const DATA: u8 = 1;
const END: u8 = 2;
pub(super) const CHUNK: usize = 128 << 10;
const TIMEOUT: Duration = Duration::from_secs(30);

fn invalid() -> Error {
    Error::Corrupt("snapshot stream".into())
}

pub(super) struct Outgoing {
    pub(super) peer: u64,
    pub(super) partition: Partition,
    pub(super) term: u64,
    updated: Instant,
    header: Option<Vec<u8>>,
    data: Vec<u8>,
    cursor: usize,
    rows: Rows,
    offset: u64,
    digest: crc32fast::Hasher,
}

impl Outgoing {
    pub(super) fn start(
        partition: Partition,
        mut message: Box<Message>,
        rows: Rows,
    ) -> Result<Self> {
        let peer = message.to;
        let term = message.term;
        let data = mem::take(&mut message.snapshot.as_mut().ok_or_else(invalid)?.data);
        let mut header = vec![BLOCK, BEGIN];
        header.extend((data.len() as u64).to_le_bytes());
        header.extend(Request::Raft(partition, message).encode());
        if data.len() > MAX_SNAPSHOT || header.len() > CHUNK {
            return Err(invalid());
        }
        let mut digest = crc32fast::Hasher::new();
        digest.update(&header);
        Ok(Self {
            peer,
            partition,
            term,
            updated: Instant::now(),
            header: Some(header),
            data,
            cursor: 0,
            rows,
            offset: 0,
            digest,
        })
    }

    pub(super) fn expired(&self) -> bool {
        self.updated.elapsed() >= TIMEOUT
    }

    pub(super) fn next(&mut self) -> Result<(Vec<u8>, bool)> {
        self.updated = Instant::now();
        if let Some(header) = self.header.take() {
            return Ok((header, false));
        }
        let mut frame = Vec::with_capacity(10 + CHUNK);
        frame.extend([BLOCK, DATA]);
        frame.extend(self.offset.to_le_bytes());
        let end = self.data.len().min(self.cursor + CHUNK);
        frame.extend_from_slice(&self.data[self.cursor..end]);
        self.cursor = end;
        if self.cursor == self.data.len() {
            self.data = Vec::new();
            self.cursor = 0;
            self.rows.fill(&mut frame, 10 + CHUNK)?;
        }
        let bytes = &frame[10..];
        if bytes.is_empty() {
            frame[1] = END;
            frame.extend(self.digest.clone().finalize().to_le_bytes());
            return Ok((frame, true));
        }
        self.digest.update(bytes);
        self.offset = self
            .offset
            .checked_add(bytes.len() as u64)
            .ok_or_else(invalid)?;
        Ok((frame, false))
    }
}

#[derive(Default)]
pub(super) struct Incoming(Option<Partial>);

struct Partial {
    connection: u64,
    updated: Instant,
    partition: Partition,
    message: Box<Message>,
    metadata: usize,
    stage: Stage,
    decoder: Decoder,
    offset: u64,
    digest: crc32fast::Hasher,
}

impl Incoming {
    pub(super) fn close(&mut self, id: u64) {
        self.0.take_if(|part| part.connection == id);
    }

    pub(super) fn expire(&mut self) {
        self.0.take_if(|part| part.updated.elapsed() >= TIMEOUT);
    }

    /// The caller closes the connection on a framing error. Ignore competing
    /// transfers while busy and orphan continuations after a timeout.
    pub(super) fn receive(
        &mut self,
        id: u64,
        bytes: &[u8],
        node: &Node,
        sender: Option<Principal>,
    ) -> Result<Option<(Partition, Message, Stage)>> {
        if self.0.as_ref().is_some_and(|part| part.connection != id) {
            return Ok(None);
        }
        let mut frame = Reader(bytes);
        if frame.byte()? != BLOCK {
            return Err(invalid());
        }
        let kind = frame.byte()?;
        let number = frame.u64()?;
        if kind == BEGIN {
            if self.0.is_some() || number > MAX_SNAPSHOT as u64 || bytes.len() > CHUNK {
                return Err(invalid());
            }
            let (partition, message) = decode_begin(frame.0, node, sender)?;
            let Some(stage) = open_stage(node, partition, message.term)? else {
                return Ok(None);
            };
            let mut digest = crc32fast::Hasher::new();
            digest.update(bytes);
            self.0 = Some(Partial {
                connection: id,
                updated: Instant::now(),
                partition,
                message,
                metadata: usize::try_from(number).map_err(|_| invalid())?,
                stage,
                decoder: Decoder::default(),
                offset: 0,
                digest,
            });
            return Ok(None);
        }
        let Some(part) = &mut self.0 else {
            return Ok(None);
        };
        if number != part.offset {
            return Err(invalid());
        }
        if kind == DATA && (1..=CHUNK).contains(&frame.0.len()) {
            part.append(frame.0)?;
            return Ok(None);
        }
        let part = self.0.take().ok_or_else(invalid)?;
        if kind != END {
            return Err(invalid());
        }
        part.finish(frame.0).map(Some)
    }
}

/// What starts a transfer: a snapshot message for this node from another voter, without its data.
fn decode_begin(
    request: &[u8],
    node: &Node,
    sender: Option<Principal>,
) -> Result<(Partition, Box<Message>)> {
    let Request::Raft(partition, message) = Request::decode(request)? else {
        return Err(invalid());
    };
    let voters = &node.cluster.nodes;
    let snapshot = message.snapshot.as_ref().ok_or_else(invalid)?;
    let meta = snapshot.get_metadata();
    let conf = meta.get_conf_state();
    if message.msg_type() != MessageType::MsgSnapshot
        || !message.entries.is_empty()
        || message.to != node.id
        || message.from == node.id
        || sender.is_some_and(|who| who != Principal::Peer(message.from))
        || !voters.contains_key(&message.from)
        || !snapshot.data.is_empty()
        || meta.index == 0
        || meta.index == u64::MAX
        || meta.term == 0
        || meta.term > message.term
        || conf.voters.len() != voters.len()
        || !voters.keys().all(|peer| conf.voters.contains(peer))
        || !conf.learners.is_empty()
        || !conf.voters_outgoing.is_empty()
        || !conf.learners_next.is_empty()
        || conf.auto_leave
    {
        return Err(invalid());
    }
    Ok((partition, message))
}

/// Where the rows of a snapshot sent in `term` go, unless the partition can't take one now.
fn open_stage(node: &Node, partition: Partition, term: u64) -> Result<Option<Stage>> {
    let runtime = node.partitions.get(&partition).ok_or_else(invalid)?;
    let Some(store) = runtime.store() else {
        return Ok(None);
    };
    // The single receiving slot covers the final store commit and activation too, even after the
    // last block left the decoder.
    let mut partitions = node.partitions.values();
    if term < runtime.term() || partitions.any(crate::Runtime::installing_snapshot) {
        return Ok(None);
    }
    Ok(Some(store.stage()?))
}

impl Partial {
    fn append(&mut self, bytes: &[u8]) -> Result<()> {
        self.updated = Instant::now();
        self.digest.update(bytes);
        self.offset = self
            .offset
            .checked_add(bytes.len() as u64)
            .ok_or_else(invalid)?;
        let data = &mut self.message.snapshot.as_mut().ok_or_else(invalid)?.data;
        let (metadata, rows) = bytes.split_at((self.metadata - data.len()).min(bytes.len()));
        data.try_reserve(metadata.len()).map_err(|_| invalid())?;
        data.extend_from_slice(metadata);
        self.decoder.append(self.partition, &mut self.stage, rows)
    }

    fn finish(self, digest: &[u8]) -> Result<(Partition, Message, Stage)> {
        let data = &self.message.get_snapshot().data;
        if digest != self.digest.finalize().to_le_bytes()
            || data.len() != self.metadata
            || !self.decoder.row.is_empty()
            || record::metadata_len(data)? != data.len()
        {
            return Err(invalid());
        }
        Ok((self.partition, *self.message, self.stage))
    }
}

/// Keep one incomplete row across block boundaries. Strict key order makes the
/// per-agent limit enforceable without tracking the entire partition.
#[derive(Default)]
struct Decoder {
    row: Vec<u8>,
    previous: Option<AgentId>,
    key: String,
    charge: usize,
}

impl Decoder {
    fn append(&mut self, partition: Partition, stage: &mut Stage, mut bytes: &[u8]) -> Result<()> {
        while !bytes.is_empty() {
            if self.row.len() < 24 {
                let count = bytes.len().min(24 - self.row.len());
                self.row.extend_from_slice(&bytes[..count]);
                bytes = &bytes[count..];
                if self.row.len() < 24 {
                    break;
                }
            }
            let mut header = Reader(&self.row[..24]);
            let agent = AgentId(header.u64()?);
            let key_len = usize::try_from(header.u64()?).map_err(|_| invalid())?;
            let value_len = usize::try_from(header.u64()?).map_err(|_| invalid())?;
            let size = key_len
                .checked_add(value_len)
                .filter(|n| *n <= MAX_STATE - PAIR_OVERHEAD)
                .ok_or_else(invalid)?;
            let count = bytes.len().min(24 + size - self.row.len());
            self.row.extend_from_slice(&bytes[..count]);
            bytes = &bytes[count..];
            if self.row.len() < 24 + size {
                break;
            }
            let (key, value) = self.row[24..].split_at(key_len);
            let key = std::str::from_utf8(key).map_err(|_| invalid())?;
            let value = std::str::from_utf8(value).map_err(|_| invalid())?;
            if !partition.holds(agent)
                || self
                    .previous
                    .is_some_and(|id| (id, self.key.as_str()) >= (agent, key))
            {
                return Err(invalid());
            }
            if self.previous != Some(agent) {
                self.charge = 0;
            }
            self.charge += pair_footprint(key, value);
            if self.charge > MAX_STATE {
                return Err(invalid());
            }
            stage.insert(agent, key, value)?;
            self.previous = Some(agent);
            self.key.clear();
            self.key.push_str(key);
            self.row.clear();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
