//! Memory that all calls of a gateway share for longer answers.

use std::sync::{Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::line::Stop;

/// How often a call that waits looks whether it was stopped.
const LOOK: Duration = Duration::from_millis(500);

/// Each call takes all that it may need at once, so that none waits for more while it holds some.
pub(crate) struct Room {
    left: Mutex<u64>,
    freed: Condvar,
}

pub(crate) struct Taken<'a> {
    room: &'a Room,
    bytes: u64,
}

impl Room {
    pub(crate) fn new(bytes: u64) -> Self {
        Self {
            left: Mutex::new(bytes),
            freed: Condvar::new(),
        }
    }

    /// None if there is none until then, or if the call is stopped.
    pub(crate) fn take(&self, bytes: u64, until: Instant, stop: &Stop) -> Option<Taken<'_>> {
        let mut left = self.left.lock().unwrap_or_else(PoisonError::into_inner);
        while *left < bytes {
            let time = until.saturating_duration_since(Instant::now());
            if time.is_zero() || stop.is_stopped() {
                return None;
            }
            let woken = self.freed.wait_timeout(left, time.min(LOOK));
            left = woken.unwrap_or_else(PoisonError::into_inner).0;
        }
        *left -= bytes;
        Some(Taken { room: self, bytes })
    }
}

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        let left = self.room.left.lock();
        *left.unwrap_or_else(PoisonError::into_inner) += self.bytes;
        self.room.freed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    #[test]
    fn a_call_waits_for_room_until_it_is_free_or_the_call_ends() {
        let room = Room::new(10);
        let stop = Stop::default();
        let late = Instant::now() + Duration::from_secs(20);
        let taken = room.take(6, late, &stop).unwrap();
        assert!(room.take(5, Instant::now(), &stop).is_none());
        assert!(room.take(4, Instant::now(), &stop).is_some());
        thread::scope(|scope| {
            let waiting = scope.spawn(|| room.take(5, late, &stop).is_some());
            drop(taken);
            assert!(waiting.join().unwrap());
        });
        let _taken = room.take(10, late, &stop).unwrap();
        thread::scope(|scope| {
            let waiting = scope.spawn(|| room.take(5, late, &stop).is_none());
            stop.stop();
            assert!(waiting.join().unwrap());
        });
        assert!(Instant::now() < late);
    }
}
