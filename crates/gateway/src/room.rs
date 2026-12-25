//! Memory that all calls of a gateway share for longer answers.
//!
//! A call takes more as its answer grows, and gives all of it back at its end. Calls that each hold
//! some could wait for each other for ever, so one at a time goes on without taking any. What all
//! hold together is then at most the whole room and one longest answer.

use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::line::Stop;

pub(crate) struct Room {
    state: Mutex<State>,
    changed: Condvar,
}

struct State {
    left: u64,
    /// Whether a call goes on beyond the room.
    is_passed: bool,
}

/// What one call holds, until this is dropped.
pub(crate) struct Share<'a> {
    room: &'a Room,
    bytes: u64,
    is_beyond: bool,
}

impl Room {
    pub(crate) fn new(bytes: u64) -> Self {
        Self {
            state: Mutex::new(State {
                left: bytes,
                is_passed: false,
            }),
            changed: Condvar::new(),
        }
    }

    pub(crate) fn share(&self) -> Share<'_> {
        Share {
            room: self,
            bytes: 0,
            is_beyond: false,
        }
    }

    /// Has the calls that wait look again whether they are stopped.
    pub(crate) fn wake(&self) {
        // With the lock, this can't fall between a call's look and its wait.
        let _state = self.state();
        self.changed.notify_all();
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Share<'_> {
    /// Waits for up to `patience` if there is no room. False if there still is none then, or if
    /// the call is stopped.
    pub(crate) fn grow(&mut self, bytes: u64, patience: Duration, stop: &Stop) -> bool {
        if self.is_beyond {
            return true;
        }
        let has_to_wait =
            |state: &mut State| state.left < bytes && state.is_passed && !stop.is_stopped();
        let state = self.room.state();
        let waited = self
            .room
            .changed
            .wait_timeout_while(state, patience, has_to_wait);
        let (mut state, _) = waited.unwrap_or_else(PoisonError::into_inner);
        if state.left >= bytes {
            state.left -= bytes;
            self.bytes += bytes;
        } else if state.is_passed {
            return false;
        } else {
            state.is_passed = true;
            self.is_beyond = true;
        }
        true
    }
}

impl Drop for Share<'_> {
    fn drop(&mut self) {
        let mut state = self.room.state();
        state.left += self.bytes;
        state.is_passed &= !self.is_beyond;
        self.room.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    #[test]
    fn one_call_at_a_time_goes_on_when_the_room_is_used_up() {
        let room = Room::new(10);
        let stop = Stop::default();
        let long = Duration::from_secs(20);
        let [mut first, mut second, mut third] = [(); 3].map(|()| room.share());
        assert!(first.grow(5, Duration::ZERO, &stop));
        assert!(second.grow(4, Duration::ZERO, &stop));
        // The first needs more than is left, and then as much as it likes.
        assert!(first.grow(2, Duration::ZERO, &stop));
        assert!(first.grow(100, Duration::ZERO, &stop));
        assert!(!second.grow(2, Duration::from_millis(1), &stop));
        assert!(second.grow(1, Duration::ZERO, &stop));
        thread::scope(|scope| {
            let waiting = scope.spawn(|| second.grow(6, long, &stop));
            assert!(!waiting.is_finished());
            drop(first);
            assert!(waiting.join().unwrap());
        });
        // Five are free again, and the second goes on beyond the room.
        assert!(!third.grow(6, Duration::ZERO, &stop));
        assert!(third.grow(5, Duration::ZERO, &stop));
        drop((second, third));
        let state = room.state();
        assert_eq!((state.left, state.is_passed), (10, false));
    }
}
