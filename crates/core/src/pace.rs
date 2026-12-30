//! Steps a second.
//!
//! A level with such a limit gives every step inside it a time of its own, so that the times are as
//! far apart as the limit says.

use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};

use crate::ids::Time;

/// In nanoseconds, as are all times here.
const SECOND: u64 = 1_000_000_000;
const MILLISECOND: u64 = 1_000_000;

/// When the time that a level gave out last is over. The next one can't begin much before that.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Pace(u64);

impl Pace {
    /// The time of one more step, now or later. What a level didn't use in the last second, it can
    /// still give out at once.
    pub(crate) fn next(&mut self, steps_a_second: NonZeroU64, now: Time) -> Time {
        let gap = SECOND / steps_a_second;
        let time = now.0.saturating_mul(MILLISECOND);
        let begin = self.0.max(time);
        self.0 = begin.saturating_add(gap);
        let begin = begin.saturating_sub(SECOND - gap).max(time);
        Time(begin.div_ceil(MILLISECOND))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_as_far_apart_as_the_limit_says_after_a_first_second_at_once() {
        for limit in [1, 3, 10, 1_000, 100_000] {
            let steps = NonZeroU64::new(limit).unwrap();
            let mut pace = Pace::default();
            let start = Time(1_000_000_000_000);
            let times: Vec<_> = (0..3 * limit).map(|_| pace.next(steps, start)).collect();
            let in_time = |after| {
                times
                    .iter()
                    .filter(|time| time.0 <= start.0 + after)
                    .count()
            };
            let limit = usize::try_from(limit).unwrap();
            assert_eq!(in_time(0), limit, "{limit} a second");
            assert!(in_time(1_000) <= 2 * limit, "{limit} a second");
            assert!(times.is_sorted() && in_time(2_100) >= 3 * limit.min(1_000));
            // After a while without steps it begins again.
            let later = Time(start.0 + 3_600_000);
            assert_eq!(pace.next(steps, later), later);
        }
    }
}
