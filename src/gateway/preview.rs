//! What a call has received of its reply so far, for clients that watch an answer grow (L5-D9). It
//! is neither journaled nor replicated and may never commit, so agents never see it.

use std::io::{self, Read};
use std::thread;
use std::time::Duration;

use crate::record::{Reader, put_bytes};
use crate::{Error, Result};

/// How long the next piece of a reply may gather after a small one. A model sends a word at a time.
const GATHER: Duration = Duration::from_millis(20);
const SMALL: usize = 4 << 10;

/// Part of the reply that an agent waits for. See [`Client::preview`](crate::Client::preview).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Preview {
    /// Another number each time a reply starts over, as after a lost connection or a failover.
    pub stream: u64,
    /// Where in the reply `bytes` start.
    pub offset: u64,
    pub bytes: Vec<u8>,
}

impl Preview {
    pub(crate) fn end(&self) -> u64 {
        self.offset + self.bytes.len() as u64
    }

    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        out.extend(self.stream.to_le_bytes());
        out.extend(self.offset.to_le_bytes());
        put_bytes(out, &self.bytes);
    }

    pub(crate) fn decode(frame: &mut Reader<'_>) -> Result<Self> {
        let part = Self {
            stream: frame.u64()?,
            offset: frame.u64()?,
            bytes: frame.bytes()?.to_vec(),
        };
        if part.offset.checked_add(part.bytes.len() as u64).is_none() {
            return Err(Error::Corrupt("preview: offset out of range".into()));
        }
        Ok(part)
    }
}

/// Reads a reply, and hands on each piece as it comes.
pub(super) struct Watched<R, F> {
    reply: R,
    stream: u64,
    offset: u64,
    hand: F,
    gather: bool,
}

impl<R: Read, F: FnMut(&Preview)> Watched<R, F> {
    pub(super) fn new(reply: R, hand: F) -> io::Result<Self> {
        let mut stream = [0; 8];
        getrandom::fill(&mut stream).map_err(io::Error::other)?;
        Ok(Self {
            reply,
            stream: u64::from_le_bytes(stream),
            offset: 0,
            hand,
            gather: false,
        })
    }
}

impl<R: Read, F: FnMut(&Preview)> Read for Watched<R, F> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        // Not by holding back what has come: the next piece may be long in coming.
        if self.gather {
            thread::sleep(GATHER);
        }
        let read = self.reply.read(buffer)?;
        if read > 0 {
            (self.hand)(&Preview {
                stream: self.stream,
                offset: self.offset,
                bytes: buffer[..read].to_vec(),
            });
        }
        self.offset += read as u64;
        self.gather = read < SMALL;
        Ok(read)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_that_ends_past_the_last_offset_is_refused() {
        let decode = |offset| {
            let mut frame = Vec::new();
            let part = Preview {
                stream: 7,
                offset,
                bytes: b"text".to_vec(),
            };
            part.encode(&mut frame);
            (part, Preview::decode(&mut Reader(&frame)))
        };
        let (last, decoded) = decode(u64::MAX - 4);
        assert_eq!(decoded.unwrap(), last);
        assert!(decode(u64::MAX - 3).1.is_err());
    }

    #[test]
    fn a_watched_reply_is_handed_on_in_pieces_and_read_whole() {
        let mut parts = Vec::new();
        let mut body = Vec::new();
        let reply = b"one ".chain(&b"two "[..]).chain(&b"three"[..]);
        let mut watched = Watched::new(reply, |part: &Preview| parts.push(part.clone())).unwrap();
        watched.read_to_end(&mut body).unwrap();
        assert_eq!(body, b"one two three");
        assert!(parts.iter().all(|part| part.stream == parts[0].stream));
        let pieces: Vec<_> = parts.iter().map(|it| (it.offset, &it.bytes[..])).collect();
        assert_eq!(pieces, [(0, &b"one "[..]), (4, b"two "), (8, b"three")]);
    }
}
