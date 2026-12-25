//! Boundaries: where they are, their limits, and what is used up of them.
//!
//! What an agent uses counts in its own boundary and in every one around it.

use serde::{Deserialize, Serialize};

use crate::ids::{AgentId, AgentRef, BoundaryId, Money, Time};
use crate::walls::Lock;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Boundary {
    /// The nearest boundary around it. None for the outermost.
    pub parent: Option<BoundaryId>,
    /// The agent that made it, if one did. It is inside that agent.
    pub maker: Option<AgentRef>,
    pub life: Life,
    /// [`Door::Among`].
    ///
    /// [`Door::Among`]: crate::Door::Among
    pub among: Lock,
    pub prefix: Prefix,
    pub limits: Limits,
    /// How many agents live in it.
    pub agents: u64,
    /// What they and the boundaries themselves store, with the room set aside for answers.
    pub bytes: u64,
    /// By [`Period::ALL`].
    pub spending: [Tally; 3],
}

/// Whether what is inside may go on. It has to be `Running` at every level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Life {
    Running,
    Paused,
    /// It is being deleted. The rows of its agents are kept until this time.
    Ending {
        keep: Time,
    },
}

/// How the ids of a boundary's agents begin: with the numbers of a client and of a customer, drawn at
/// random by whoever makes their boundaries, since the first bits choose the partition. 0 is none.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Prefix {
    pub client: u32,
    pub customer: u32,
}

impl Prefix {
    pub const NONE: Self = Self {
        client: 0,
        customer: 0,
    };

    /// Whether a boundary inside one with `outer` may have this one: it can add a number, and never
    /// change one.
    pub(crate) fn refines(self, outer: Self) -> bool {
        let keeps = |inner, outer| outer == 0 || inner == outer;
        keeps(self.client, outer.client)
            && keeps(self.customer, outer.customer)
            && (self.customer == 0 || self.client != 0)
    }

    pub fn covers(self, agent: AgentId) -> bool {
        let prefix = u128::from(self.client) << 32 | u128::from(self.customer);
        agent.0 >> 64 == prefix
    }
}

/// What is chosen about a boundary when it is made.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NewBoundary {
    pub prefix: Prefix,
    pub limits: Limits,
}

/// The largest number is no limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Limits {
    pub day: Money,
    pub month: Money,
    pub all: Money,
    pub agents: u64,
    pub bytes: u64,
}

impl Limits {
    pub const NONE: Self = Self {
        day: Money::MAX,
        month: Money::MAX,
        all: Money::MAX,
        agents: u64::MAX,
        bytes: u64::MAX,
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
    pub level: BoundaryId,
    pub period: Period,
}

impl Boundary {
    pub(crate) fn new(parent: Option<BoundaryId>, new: NewBoundary) -> Self {
        Self {
            parent,
            maker: None,
            life: Life::Running,
            among: Lock::Shut,
            prefix: new.prefix,
            limits: new.limits,
            agents: 0,
            bytes: 0,
            spending: Period::ALL.map(|_| Tally {
                number: 0,
                spent: Money::ZERO,
                held: Money::ZERO,
            }),
        }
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
