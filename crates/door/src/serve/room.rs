//! Memory that many share, so that a few large things can't take all there is.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use hyper::body::Bytes;

/// How many bytes there may be of something at once. Whoever has some holds a [`Held`] for them.
#[derive(Debug)]
pub struct Room {
    left: AtomicUsize,
}

/// A part of the room, until it is dropped.
#[derive(Debug)]
pub struct Held {
    room: Arc<Room>,
    bytes: usize,
}

struct Kept {
    bytes: Vec<u8>,
    _held: Held,
}

impl Room {
    pub fn new(bytes: usize) -> Arc<Self> {
        Arc::new(Self {
            left: AtomicUsize::new(bytes),
        })
    }

    /// None if there isn't so much.
    pub fn take(self: &Arc<Self>, bytes: usize) -> Option<Held> {
        let take = |left: usize| left.checked_sub(bytes);
        self.left.fetch_update(Relaxed, Relaxed, take).ok()?;
        Some(Held {
            room: self.clone(),
            bytes,
        })
    }
}

impl Held {
    /// Whether there was so much more.
    pub(super) fn grow(&mut self, bytes: usize) -> bool {
        let Some(mut more) = self.room.take(bytes) else {
            return false;
        };
        self.bytes += std::mem::take(&mut more.bytes);
        true
    }

    /// Lets the room go once the last of these bytes is written.
    pub(super) fn keep(self, bytes: Vec<u8>) -> Bytes {
        Bytes::from_owner(Kept { bytes, _held: self })
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.room.left.fetch_add(self.bytes, Relaxed);
    }
}

impl AsRef<[u8]> for Kept {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_comes_back_when_it_is_let_go() {
        let room = Room::new(10);
        let mut first = room.take(4).unwrap();
        assert!(first.grow(5));
        assert!(!first.grow(2));
        assert!(room.take(2).is_none());
        let second = room.take(1).unwrap();
        drop(first);
        assert!(room.take(10).is_none());
        drop(second);
        assert!(room.take(10).is_some());
    }

    #[test]
    fn what_is_being_written_keeps_its_room() {
        let room = Room::new(10);
        let mut bytes = room.take(10).unwrap().keep(vec![1; 10]);
        let rest = bytes.split_off(5);
        drop(bytes);
        assert!(room.take(1).is_none());
        drop(rest);
        assert!(room.take(10).is_some());
    }
}
