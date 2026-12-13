//! Large snapshots travel as consecutive blocks on one peer connection. Normal
//! traffic can interleave. Keep one transfer in each direction across the node,
//! and give Raft only complete, verified messages. A lost transfer is retried by Raft.

use std::mem;
use std::time::{Duration, Instant};

use raft::eraftpb::MessageType;

use super::Request;
use crate::record::{MAX_SNAPSHOT, Reader, put_bytes};
use crate::{Error, Result};

pub(super) const BLOCK: u8 = 8;
pub(super) const CHUNK: usize = 128 << 10;
const TIMEOUT: Duration = Duration::from_secs(30);

fn payload(request: &mut Request) -> Option<&mut Vec<u8>> {
    let Request::Raft(_, message) = request else {
        return None;
    };
    if message.msg_type() != MessageType::MsgSnapshot || !message.entries.is_empty() {
        return None;
    }
    Some(&mut message.snapshot.as_mut()?.data)
}

pub(super) struct Outgoing {
    pub(super) peer: u64,
    updated: Instant,
    header: Vec<u8>,
    data: Vec<u8>,
    offset: usize,
    digest: crc32fast::Hasher,
}

impl Outgoing {
    pub(super) fn start(peer: u64, mut request: Request) -> Option<Self> {
        let data = mem::take(payload(&mut request)?);
        if data.len() > MAX_SNAPSHOT || data.is_empty() {
            return None;
        }
        let header = request.encode();
        let mut digest = crc32fast::Hasher::new();
        digest.update(&header);
        Some(Self {
            peer,
            updated: Instant::now(),
            header,
            data,
            offset: 0,
            digest,
        })
    }

    pub(super) fn expired(&self) -> bool {
        self.updated.elapsed() >= TIMEOUT
    }

    pub(super) fn next(&mut self) -> (Vec<u8>, bool) {
        self.updated = Instant::now();
        let mut frame = vec![BLOCK];
        frame.extend((self.offset as u64).to_le_bytes());
        if self.offset == 0 {
            frame.extend((self.data.len() as u64).to_le_bytes());
            put_bytes(&mut frame, &self.header);
        }
        let end = (self.offset + CHUNK).min(self.data.len());
        let block = &self.data[self.offset..end];
        self.digest.update(block);
        self.offset = end;
        frame.extend(block);
        let done = end == self.data.len();
        if done {
            frame.extend(self.digest.clone().finalize().to_le_bytes());
        }
        (frame, done)
    }
}

#[derive(Default)]
pub(super) struct Incoming(Option<Partial>);

struct Partial {
    connection: u64,
    updated: Instant,
    request: Request,
    len: usize,
    digest: crc32fast::Hasher,
}

impl Incoming {
    pub(super) fn close(&mut self, id: u64) {
        self.0.take_if(|part| part.connection == id);
    }

    pub(super) fn expire(&mut self) {
        self.0.take_if(|part| part.updated.elapsed() >= TIMEOUT);
    }

    /// The caller closes this connection on any framing error. Ignore competing
    /// transfers while busy and orphan continuations after a timeout.
    pub(super) fn receive(&mut self, id: u64, bytes: &[u8]) -> Result<Option<Request>> {
        let invalid = || Error::Corrupt("snapshot block".into());
        if self.0.as_ref().is_some_and(|part| part.connection != id) {
            return Ok(None);
        }
        let mut frame = Reader(bytes);
        if frame.byte()? != BLOCK {
            return Err(invalid());
        }
        let offset = frame.u64()?;
        if offset == 0 {
            let len = frame.u64()?;
            let header = frame.bytes()?;
            if self.0.is_some() || len == 0 || len > MAX_SNAPSHOT as u64 || header.len() > CHUNK {
                return Err(invalid());
            }
            let mut request = Request::decode(header)?;
            if !payload(&mut request).ok_or_else(invalid)?.is_empty() {
                return Err(invalid());
            }
            let mut digest = crc32fast::Hasher::new();
            digest.update(header);
            self.0 = Some(Partial {
                connection: id,
                updated: Instant::now(),
                request,
                len: usize::try_from(len).map_err(|_| invalid())?,
                digest,
            });
        }
        let Some(part) = &mut self.0 else {
            return Ok(None);
        };
        let data = payload(&mut part.request).ok_or_else(invalid)?;
        let remaining = part.len - data.len();
        let size = remaining.min(CHUNK);
        let done = size == remaining;
        if offset != data.len() as u64 || frame.0.len() != size + usize::from(done) * 4 {
            return Err(invalid());
        }
        let (block, trailer) = frame.0.split_at(size);
        part.digest.update(block);
        data.try_reserve(size).map_err(|_| invalid())?;
        data.extend(block);
        part.updated = Instant::now();
        if !done {
            return Ok(None);
        }
        let part = self.0.take().ok_or_else(invalid)?;
        if trailer != part.digest.finalize().to_le_bytes() {
            return Err(invalid());
        }
        Ok(Some(part.request))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Message, Partition};
    use raft::eraftpb::Snapshot;

    fn snapshot() -> Request {
        let mut message = Message {
            from: 1,
            to: 2,
            term: 7,
            snapshot: Some(Snapshot {
                data: vec![19; CHUNK * 2 + 1],
                ..Snapshot::default()
            }),
            ..Message::default()
        };
        message.set_msg_type(MessageType::MsgSnapshot);
        Request::Raft(Partition::ALL, Box::new(message))
    }

    #[test]
    fn a_stalled_peer_releases_both_transfer_slots() {
        let mut sender = Outgoing::start(2, snapshot()).unwrap();
        let mut receiver = Incoming::default();
        let (first, _) = sender.next();
        receiver.receive(1, &first).unwrap();
        sender.updated -= TIMEOUT;
        receiver.0.as_mut().unwrap().updated -= TIMEOUT;
        assert!(sender.expired());
        receiver.expire();
        assert!(receiver.0.is_none());
        receiver.receive(2, &first).unwrap();
        assert_eq!(receiver.0.unwrap().connection, 2);
    }

    #[test]
    fn interrupted_streams_never_splice_peers_or_pass_partial_snapshots() {
        let mut sender = Outgoing::start(2, snapshot()).unwrap();
        let mut receiver = Incoming::default();
        let (first, false) = sender.next() else {
            panic!()
        };
        let (middle, false) = sender.next() else {
            panic!()
        };
        let (last, true) = sender.next() else {
            panic!()
        };
        assert!(receiver.receive(1, &first).unwrap().is_none());
        assert!(receiver.receive(2, &middle).unwrap().is_none());
        assert!(receiver.receive(1, &last).is_err());
        receiver.close(1);
        assert!(receiver.receive(2, &last).unwrap().is_none());
        assert!(receiver.receive(2, &first).unwrap().is_none());
        assert!(receiver.receive(2, &middle).unwrap().is_none());
        let complete = receiver.receive(2, &last).unwrap().unwrap();
        assert_eq!(complete.encode(), snapshot().encode());
    }

    #[test]
    fn reject_bad_lengths_and_checksums_before_raft() {
        let mut sender = Outgoing::start(2, snapshot()).unwrap();
        let mut receiver = Incoming::default();
        let mut first = sender.next().0;
        first[9..17].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(receiver.receive(1, &first).is_err());
        assert!(receiver.0.is_none());
        let mut sender = Outgoing::start(2, snapshot()).unwrap();
        let mut first = sender.next().0;
        *first.last_mut().unwrap() ^= 1;
        assert!(receiver.receive(1, &first).unwrap().is_none());
        assert!(receiver.receive(1, &sender.next().0).unwrap().is_none());
        assert!(receiver.receive(1, &sender.next().0).is_err());
        assert!(receiver.0.is_none());
    }
}
