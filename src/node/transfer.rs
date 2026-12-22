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

// Deliberately distinct from the old whole-image format (8).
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
            let Request::Raft(partition, message) = Request::decode(frame.0)? else {
                return Err(invalid());
            };
            let runtime = node.partitions.get(&partition).ok_or_else(invalid)?;
            let snapshot = message.snapshot.as_ref().ok_or_else(invalid)?;
            let meta = snapshot.get_metadata();
            let conf = meta.get_conf_state();
            if message.msg_type() != MessageType::MsgSnapshot
                || !message.entries.is_empty()
                || message.to != node.id
                || message.from == node.id
                || sender.is_some_and(|who| who != Principal::Peer(message.from))
                || !node.cluster.nodes.contains_key(&message.from)
                || !snapshot.data.is_empty()
                || meta.index == 0
                || meta.index == u64::MAX
                || meta.term == 0
                || meta.term > message.term
                || conf.voters.len() != node.cluster.nodes.len()
                || !node
                    .cluster
                    .nodes
                    .keys()
                    .all(|peer| conf.voters.contains(peer))
                || !conf.learners.is_empty()
                || !conf.voters_outgoing.is_empty()
                || !conf.learners_next.is_empty()
                || conf.auto_leave
            {
                return Err(invalid());
            }
            // The single receiving slot covers the final store commit and
            // activation too, even after the last block left this decoder.
            let Some(store) = runtime.store() else {
                return Ok(None);
            };
            if message.term < runtime.term()
                || node
                    .partitions
                    .values()
                    .any(crate::Runtime::installing_snapshot)
            {
                return Ok(None);
            }
            let mut digest = crc32fast::Hasher::new();
            digest.update(bytes);
            self.0 = Some(Partial {
                connection: id,
                updated: Instant::now(),
                partition,
                message,
                metadata: usize::try_from(number).map_err(|_| invalid())?,
                stage: store.stage()?,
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
        let data = &part.message.get_snapshot().data;
        if kind != END
            || frame.0 != part.digest.finalize().to_le_bytes()
            || data.len() != part.metadata
            || !part.decoder.row.is_empty()
            || record::metadata_len(data)? != data.len()
        {
            return Err(invalid());
        }
        Ok(Some((part.partition, *part.message, part.stage)))
    }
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
mod tests {
    use raft::eraftpb::{ConfState, Snapshot, SnapshotMetadata};
    use std::path::Path;

    use super::*;
    use crate::journal::{Journal, Write};
    use crate::node::writer;
    use crate::store::Store;
    use crate::{Cluster, State};

    fn open(path: &Path) -> Node {
        let cluster = Cluster {
            nodes: (1..=3)
                .map(|id| (id, "127.0.0.1:0".parse().unwrap()))
                .collect(),
            depth: 0,
        };
        let mut node = Node::open(path, 2, cluster).unwrap();
        node.partitions
            .get_mut(&Partition::ALL)
            .unwrap()
            .stream_snapshots();
        node
    }

    fn snapshot() -> Message {
        let mut message = Message {
            from: 1,
            to: 2,
            term: 7,
            snapshot: Some(Snapshot {
                data: Vec::new(),
                metadata: Some(SnapshotMetadata {
                    conf_state: Some(ConfState::from((vec![1, 2, 3], vec![]))),
                    index: 31,
                    term: 7,
                }),
            }),
            ..Message::default()
        };
        message.set_msg_type(MessageType::MsgSnapshot);
        message
    }

    fn sender(store: &mut Store) -> Outgoing {
        Outgoing::start(Partition::ALL, Box::new(snapshot()), store.rows().unwrap()).unwrap()
    }

    #[test]
    fn a_stalled_peer_releases_both_transfer_slots() {
        let dir = tempfile::tempdir().unwrap();
        let mut node = open(dir.path());
        let runtime = node.partitions.get_mut(&Partition::ALL).unwrap();
        let mut sender = sender(runtime.store_mut().unwrap());
        let mut receiver = Incoming::default();
        let first = sender.next().unwrap().0;
        receiver.receive(1, &first, &node, None).unwrap();
        sender.updated -= TIMEOUT;
        receiver.0.as_mut().unwrap().updated -= TIMEOUT;
        assert!(sender.expired());
        receiver.expire();
        assert!(receiver.0.is_none());
        receiver.receive(2, &first, &node, None).unwrap();
        assert_eq!(receiver.0.unwrap().connection, 2);
    }

    #[test]
    fn interrupted_streams_never_splice_peers_or_publish_partial_rows() {
        let dir = tempfile::tempdir().unwrap();
        let node = open(dir.path());
        let mut source = Store::open(&dir.path().join("source"), 8, 0, 0, 0).unwrap();
        let state = State::from([("é".into(), "v".repeat(CHUNK * 2))]);
        source.write(31, vec![(AgentId(9), state.clone())]).unwrap();
        let mut sender = sender(&mut source);
        let mut receiver = Incoming::default();
        let mut frames = Vec::new();
        loop {
            let (block, done) = sender.next().unwrap();
            frames.push(block);
            if done {
                break;
            }
        }
        assert_eq!(frames.len(), 5);
        let receive = |rx: &mut Incoming, id, i: usize| rx.receive(id, &frames[i], &node, None);
        assert!(receive(&mut receiver, 1, 0).unwrap().is_none());
        assert!(receive(&mut receiver, 2, 1).unwrap().is_none());
        assert!(receive(&mut receiver, 1, 2).is_err());
        receiver.close(1);
        assert!(receive(&mut receiver, 2, 4).unwrap().is_none());
        for i in 0..4 {
            assert!(receive(&mut receiver, 2, i).unwrap().is_none());
        }
        let (partition, message, stage) = receive(&mut receiver, 2, 4).unwrap().unwrap();
        assert_eq!(message, snapshot());
        let mut node = node;
        let runtime = node.partitions.get_mut(&partition).unwrap();
        runtime.receive_staged(message, stage).unwrap();
        assert!(
            runtime
                .store()
                .unwrap()
                .state(AgentId(9))
                .unwrap()
                .is_empty()
        );
        assert!(runtime.take_messages().is_empty(), "ack before durability");
        // A second transfer in the same poll must not replace the pending checkpoint.
        assert!(
            receiver
                .receive(3, &frames[0], &node, None)
                .unwrap()
                .is_none()
        );
        assert!(receiver.0.is_none());
        node.propose().unwrap();
        assert_eq!(
            node.partitions[&partition]
                .store()
                .unwrap()
                .state(AgentId(9))
                .unwrap(),
            state
        );
        assert!(!node.take_messages().is_empty());
        // A stale snapshot after sync cannot erase already installed rows either.
        let runtime = node.partitions.get_mut(&partition).unwrap();
        let empty = runtime.store().unwrap().stage().unwrap();
        runtime.receive_staged(snapshot(), empty).unwrap();
        node.propose().unwrap();
        drop(node);
        let journal = dir.path().join("journal");
        assert!(end(&journal) < 1024, "the rows are in the store alone");
        let node = open(dir.path());
        assert_eq!(
            node.partitions[&partition]
                .store()
                .unwrap()
                .state(AgentId(9))
                .unwrap(),
            state
        );
    }

    /// Where the journal's last frame ends, and its zeros begin.
    fn end(journal: &std::path::Path) -> u64 {
        let bytes = std::fs::read(journal).unwrap();
        1 + bytes.iter().rposition(|&byte| byte != 0).unwrap() as u64
    }

    #[test]
    fn an_earlier_sync_cannot_activate_or_acknowledge_a_staged_snapshot() {
        for finish_install in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut node = open(dir.path());
            node.partitions
                .get_mut(&Partition::ALL)
                .unwrap()
                .campaign()
                .unwrap();
            let mut vote = node.take_batch();
            assert!(!vote.is_empty());
            let journal = node.journal.as_mut().unwrap();
            writer::commit(&mut vote, journal, Journal::sync).unwrap();

            // The transfer finishes before the event loop observes the vote's sync.
            let runtime = node.partitions.get_mut(&Partition::ALL).unwrap();
            let id = AgentId(1);
            let mut stage = runtime.store().unwrap().stage().unwrap();
            stage.insert(id, "key", "new").unwrap();
            runtime.receive_staged(snapshot(), stage).unwrap();
            node.persisted(vote).unwrap();
            let state = |node: &Node| {
                node.partitions[&Partition::ALL]
                    .store()
                    .unwrap()
                    .state(id)
                    .unwrap()
            };
            let acknowledged = |node: &mut Node| {
                node.take_messages().iter().any(|(_, request)| {
                    matches!(request, Request::Raft(_, msg)
                        if msg.msg_type() == MessageType::MsgAppendResponse
                            && !msg.reject && msg.index == 31)
                })
            };
            assert!(state(&node).is_empty());
            assert!(!acknowledged(&mut node));
            if finish_install {
                node.propose().unwrap();
                assert_eq!(state(&node)["key"], "new");
                assert!(acknowledged(&mut node));
            }
            let expected = state(&node);
            drop(node);
            assert_eq!(state(&open(dir.path())), expected);
        }
    }

    #[test]
    fn a_complete_base_selects_the_store_even_if_hard_state_is_torn() {
        for durable_base in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut node = open(dir.path());
            let runtime = node.partitions.get_mut(&Partition::ALL).unwrap();
            let mut stage = runtime.store().unwrap().stage().unwrap();
            stage.insert(AgentId(1), "key", "new").unwrap();
            runtime.receive_staged(snapshot(), stage).unwrap();
            let (writes, checkpoint) = runtime.take_writes();
            let mut checkpoint = checkpoint.unwrap();
            checkpoint.prepare().unwrap();
            drop(checkpoint);
            assert!(matches!(
                writes.as_slice(),
                [Write::Install(_), Write::State(_)]
            ));
            let wal = dir.path().join("journal");
            let before = wal.metadata().unwrap().len();
            let journal = node.journal.as_mut().unwrap();
            journal.write(0, writes).unwrap();
            journal.sync().unwrap();
            let after = end(&wal);
            drop(node);
            // Tear one shared append inside BASE or its following HardState.
            let cut = if durable_base { after - 1 } else { before + 1 };
            std::fs::OpenOptions::new()
                .write(true)
                .open(&wal)
                .unwrap()
                .set_len(cut)
                .unwrap();
            let node = open(dir.path());
            let runtime = &node.partitions[&Partition::ALL];
            let state = runtime.store().unwrap().state(AgentId(1)).unwrap();
            if durable_base {
                assert_eq!(state["key"], "new");
                assert_eq!(runtime.term(), 7);
            } else {
                assert!(state.is_empty());
            }
            drop(node);
            let node = open(dir.path());
            assert_eq!(
                node.partitions[&Partition::ALL]
                    .store()
                    .unwrap()
                    .state(AgentId(1))
                    .unwrap(),
                state
            );
        }
    }

    #[test]
    fn reject_bad_lengths_identity_and_checksums_before_raft() {
        let dir = tempfile::tempdir().unwrap();
        let mut node = open(dir.path());
        let runtime = node.partitions.get_mut(&Partition::ALL).unwrap();
        let mut sender = sender(runtime.store_mut().unwrap());
        let mut receiver = Incoming::default();
        let first = sender.next().unwrap().0;
        assert!(
            receiver
                .receive(1, &first, &node, Some(Principal::Peer(3)))
                .is_err()
        );
        let mut invalid = first.clone();
        invalid[2..10].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(receiver.receive(1, &invalid, &node, None).is_err());
        assert!(receiver.0.is_none());
        receiver
            .receive(1, &first, &node, Some(Principal::Peer(1)))
            .unwrap();
        let (mut last, done) = sender.next().unwrap();
        assert!(done);
        *last.last_mut().unwrap() ^= 1;
        assert!(receiver.receive(1, &last, &node, None).is_err());
        assert!(receiver.0.is_none());
        assert_eq!(node.partitions[&Partition::ALL].term(), 0);
    }

    #[test]
    fn check_split_headers_order_partition_utf8_and_agent_budget() {
        let dir = tempfile::tempdir().unwrap();
        let node = open(dir.path());
        let mut stage = node.partitions[&Partition::ALL]
            .store()
            .unwrap()
            .stage()
            .unwrap();
        let mut decoder = Decoder::default();
        let mut row = vec![0; 24];
        row[8] = 1;
        row.push(b'a');
        let mut append = |bytes: &[u8]| decoder.append(Partition::ALL, &mut stage, bytes);
        for byte in &row {
            append(&[*byte]).unwrap();
        }
        assert!(append(&row).is_err());
        let wrong = Partition {
            depth: 1,
            prefix: 1,
        };
        assert!(Decoder::default().append(wrong, &mut stage, &row).is_err());
        let mut full = Decoder {
            previous: Some(AgentId(0)),
            charge: MAX_STATE - 64,
            ..Decoder::default()
        };
        assert!(full.append(Partition::ALL, &mut stage, &row).is_err());
        row[24] = 255;
        assert!(
            Decoder::default()
                .append(Partition::ALL, &mut stage, &row)
                .is_err()
        );
        row[8..16].fill(255);
        assert!(
            Decoder::default()
                .append(Partition::ALL, &mut stage, &row)
                .is_err()
        );
    }
}
