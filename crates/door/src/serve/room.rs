//! The memory that bodies and answers share, so that many large ones can't take all there is.

use std::cell::Cell;
use std::rc::Rc;

pub(super) struct Room {
    left: Cell<usize>,
}

/// A part of the room, until it is dropped.
pub(super) struct Held {
    room: Rc<Room>,
    bytes: usize,
}

impl Room {
    pub(super) fn new(bytes: usize) -> Rc<Self> {
        Rc::new(Self {
            left: Cell::new(bytes),
        })
    }

    /// None if there isn't so much.
    pub(super) fn take(self: &Rc<Self>, bytes: usize) -> Option<Held> {
        self.left.set(self.left.get().checked_sub(bytes)?);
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
}

impl Drop for Held {
    fn drop(&mut self) {
        self.room.left.set(self.room.left.get() + self.bytes);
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
}
