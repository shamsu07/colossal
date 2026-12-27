//! Limits, and what is used up of them.
//!
//! What an agent uses counts at the agent, and at every agent and boundary around it. So whatever is
//! inside a level can never get more than that level has left, however it is spread.

use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};

use crate::ids::{Money, Place, Time};
use crate::pace::Pace;

/// Of an agent or a boundary, for itself and everything inside.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Budget {
    pub limits: Limits,
    /// How many living agents are inside. An agent isn't inside itself.
    pub agents: u64,
    /// What is stored, with the room set aside for answers.
    pub bytes: u64,
    /// By [`Period::ALL`].
    pub spending: [Tally; 3],
    pub pace: Pace,
}

/// The largest number is no limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(into = "Stored", try_from = "Stored")]
pub struct Limits {
    pub day: Money,
    pub month: Money,
    pub all: Money,
    pub agents: u64,
    pub bytes: u64,
    /// A second. There is no 0, since an agent that waits for its next step would wait for ever.
    pub steps: NonZeroU64,
}

/// As they are saved: each is one more than it is, and no limit is 0. Most agents have none, and small
/// numbers take one byte instead of ten.
type Stored = [u64; 6];

impl From<Limits> for Stored {
    fn from(limits: Limits) -> Self {
        let Limits {
            day,
            month,
            all,
            agents,
            bytes,
            steps,
        } = limits;
        [day.0, month.0, all.0, agents, bytes, steps.get()].map(|limit| limit.wrapping_add(1))
    }
}

impl TryFrom<Stored> for Limits {
    type Error = &'static str;

    fn try_from(stored: Stored) -> Result<Self, Self::Error> {
        let [day, month, all, agents, bytes, steps] = stored.map(|limit| limit.wrapping_sub(1));
        Ok(Self {
            day: Money(day),
            month: Money(month),
            all: Money(all),
            agents,
            bytes,
            steps: NonZeroU64::new(steps).ok_or("no steps at all")?,
        })
    }
}

impl Limits {
    pub const NONE: Self = Self {
        day: Money::MAX,
        month: Money::MAX,
        all: Money::MAX,
        agents: u64::MAX,
        bytes: u64::MAX,
        steps: NonZeroU64::MAX,
    };

    pub fn money(&self, period: Period) -> Money {
        match period {
            Period::Day => self.day,
            Period::Month => self.month,
            Period::All => self.all,
        }
    }
}

/// The time that a limit on money is for. Days and months are those of UTC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Period {
    Day,
    Month,
    All,
}

impl Period {
    pub const ALL: [Self; 3] = [Self::Day, Self::Month, Self::All];

    /// The number of the day or month that `time` is in.
    pub fn number(self, time: Time) -> u64 {
        let days = time.0 / 86_400_000;
        match self {
            Self::Day => days,
            Self::Month => month(days),
            Self::All => 0,
        }
    }
}

/// Counts months from March of the year 0, which puts the leap day at the end of a year.
fn month(days_since_1970: u64) -> u64 {
    let days = days_since_1970 + 719_468;
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1_460 + day / 36_524 - day / 146_096) / 365;
    let day_of_year = day - (365 * year + year / 4 - year / 100);
    (era * 400 + year) * 12 + (5 * day_of_year + 2) / 153
}

/// The money of one period. An attempt counts in the period in which its money was set aside, also
/// if it is settled in a later one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Tally {
    pub number: u64,
    pub spent: Money,
    /// Set aside for attempts that aren't settled.
    pub held: Money,
}

impl Tally {
    /// This tally if `number` is its period, else a new one.
    #[must_use]
    pub fn of(self, number: u64) -> Self {
        if self.number == number {
            return self;
        }
        Self {
            number,
            spent: Money::ZERO,
            held: Money::ZERO,
        }
    }

    pub fn left(&self, limit: Money) -> Money {
        limit.less(self.spent.plus(self.held))
    }
}

/// A level that has too little money left.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Short {
    pub level: Place,
    pub period: Period,
}

impl Budget {
    pub(crate) fn new(limits: Limits) -> Self {
        Self {
            limits,
            agents: 0,
            bytes: 0,
            spending: Period::ALL.map(|_| Tally {
                number: 0,
                spent: Money::ZERO,
                held: Money::ZERO,
            }),
            pace: Pace::default(),
        }
    }

    /// Sets other limits. Steps that have a time keep it, and those after them don't wait for it.
    pub(crate) fn limit(&mut self, limits: Limits) {
        self.limits = limits;
        self.pace = Pace::default();
    }

    /// The period with the least money left at `now`, and how much that is.
    pub(crate) fn least_money(&self, now: Time) -> (Period, Money) {
        let mut least = (Period::All, Money::MAX);
        for (period, tally) in Period::ALL.into_iter().zip(self.spending) {
            let left = tally.of(period.number(now)).left(self.limits.money(period));
            if left < least.1 {
                least = (period, left);
            }
        }
        least
    }

    pub(crate) fn set_aside(&mut self, amount: Money, now: Time) {
        for (period, tally) in Period::ALL.into_iter().zip(&mut self.spending) {
            *tally = tally.of(period.number(now));
            tally.held = tally.held.plus(amount);
        }
    }

    /// Turns what was set aside at `since` into what was spent.
    pub(crate) fn spend(&mut self, aside: Money, since: Time, cost: Money) {
        for (period, tally) in Period::ALL.into_iter().zip(&mut self.spending) {
            if tally.number == period.number(since) {
                tally.held = tally.held.less(aside);
                tally.spent = tally.spent.plus(cost);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_month_begins_on_its_first_day() {
        let day = 86_400_000;
        let month = |time| Period::Month.number(Time(time));
        // 1 January, 31 January, 1 February 1970; 29 February and 1 March 2000.
        assert_eq!(month(0), month(30 * day + day - 1));
        assert_eq!(month(0) + 1, month(31 * day));
        let leap_day = 11_016 * day;
        assert_eq!(month(leap_day - 28 * day), month(leap_day));
        assert_eq!(month(leap_day) + 1, month(leap_day + day));
        assert_eq!(month(0) + 361, month(leap_day));
    }
}
