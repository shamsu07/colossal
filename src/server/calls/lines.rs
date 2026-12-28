//! Whose turn it is. Attempts wait here as names only, in a line for each key, and the lines take turns.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;
use std::time::Instant;

use colossal_core::{Attempt, BoundaryId, Found, Name};

/// Whose calls wait for each other.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Keeper {
    pub(super) owner: BoundaryId,
    what: What,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum What {
    Key(Name),
    /// It has no key.
    Tool(Name),
}

/// An attempt that needs a gateway.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Need {
    /// To be named in the claim of a `once` call.
    Claim(Attempt),
    /// To send it.
    Send(Attempt),
}

/// What became of a turn.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Turn {
    Taken,
    /// Nothing of this line can go on now.
    Blocked,
    /// Nor until the owner has a gateway and its lines [go on](Lines::go_on).
    Parked,
    /// It belongs into this keeper's line by now.
    Moved(Keeper),
}

#[derive(Debug, Default)]
pub(super) struct Lines {
    needs: BTreeMap<Keeper, VecDeque<Need>>,
    /// All that waits in some line, each in one place. A leader asks again for all that a boundary's
    /// calls need when the boundary goes on, and when it leads for another time.
    waiting: BTreeSet<Need>,
    /// Each line once, by when its next turn is.
    turns: VecDeque<Keeper>,
    /// The lines that have no turns, since their owners have no gateway. There may be very many.
    parked: BTreeSet<Keeper>,
    /// The lines in which nothing goes on before then.
    pauses: BTreeMap<Keeper, Instant>,
}

impl Keeper {
    pub(super) fn of(found: &Found) -> Self {
        let what = match &found.tool.key {
            Some(key) => What::Key(key.name.clone()),
            None => What::Tool(found.name.clone()),
        };
        Self {
            owner: found.owner,
            what,
        }
    }
}

impl Lines {
    /// Puts it at the end of this keeper's line, unless it waits somewhere already.
    pub(super) fn add(&mut self, keeper: Keeper, need: Need) {
        if self.waiting.insert(need) {
            self.of(keeper).push_back(need);
        }
    }

    /// The same at the beginning, for what has had its turn.
    pub(super) fn add_first(&mut self, keeper: Keeper, need: Need) {
        if self.waiting.insert(need) {
            self.of(keeper).push_front(need);
        }
    }

    fn of(&mut self, keeper: Keeper) -> &mut VecDeque<Need> {
        self.needs.entry(keeper).or_insert_with_key(|keeper| {
            self.turns.push_back(keeper.clone());
            VecDeque::new()
        })
    }

    fn parked(&self, owner: BoundaryId) -> Vec<Keeper> {
        // No keeper of the owner comes before this one.
        let what = What::Key(Name::default());
        let parked = self.parked.range(Keeper { owner, what }..);
        let own = parked.take_while(|keeper| keeper.owner == owner);
        own.cloned().collect()
    }

    /// The first need of each parked line of this owner, without those that are over.
    pub(super) fn firsts(
        &mut self,
        owner: BoundaryId,
        mut is_over: impl FnMut(Need) -> io::Result<bool>,
    ) -> io::Result<Vec<Need>> {
        let mut firsts = Vec::new();
        for keeper in self.parked(owner) {
            let line = self.needs.entry(keeper).or_default();
            while let Some(&first) = line.front() {
                if !is_over(first)? {
                    firsts.push(first);
                    break;
                }
                line.pop_front();
                self.waiting.remove(&first);
            }
        }
        Ok(firsts)
    }

    /// Gives the parked lines of this owner turns again.
    pub(super) fn go_on(&mut self, owner: BoundaryId) {
        for keeper in self.parked(owner) {
            self.parked.remove(&keeper);
            self.turns.push_back(keeper);
        }
    }

    pub(super) fn pause(&mut self, keeper: Keeper, until: Instant) {
        let last = self.pauses.entry(keeper).or_insert(until);
        *last = until.max(*last);
    }

    /// Gives each line its turn, again and again until all are empty or blocked.
    pub(super) fn go_round(
        &mut self,
        mut take: impl FnMut(&Keeper, Need) -> io::Result<Turn>,
    ) -> io::Result<()> {
        let now = Instant::now();
        self.pauses.retain(|_, until| *until > now);
        let mut blocked = VecDeque::new();
        while let Some(keeper) = self.turns.pop_front() {
            let Some(&need) = self.needs.get(&keeper).and_then(VecDeque::front) else {
                self.needs.remove(&keeper);
                continue;
            };
            let turn = if self.pauses.contains_key(&keeper) {
                Turn::Blocked
            } else {
                take(&keeper, need)?
            };
            match turn {
                Turn::Taken => {
                    self.waiting.remove(&need);
                    self.of(keeper.clone()).pop_front();
                    self.turns.push_back(keeper);
                }
                Turn::Blocked => blocked.push_back(keeper),
                Turn::Parked => {
                    self.parked.insert(keeper);
                }
                Turn::Moved(other) => {
                    self.waiting.remove(&need);
                    self.of(keeper.clone()).pop_front();
                    self.turns.push_back(keeper);
                    self.add(other, need);
                }
            }
        }
        self.turns = blocked;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use colossal_core::testing::scripts::provider;
    use colossal_core::{
        AgentId, AgentRef, CallName, EffectId, RecordNumber, StepNumber, Tool, TurnNumber,
    };

    use super::*;

    fn keeper(tool: &str) -> Keeper {
        Keeper::of(&Found {
            name: tool.into(),
            owner: BoundaryId(1),
            tool: Tool {
                key: None,
                ..provider()
            },
        })
    }

    fn need(agent: u128) -> Need {
        let agent = AgentRef {
            id: AgentId(agent),
            birth: RecordNumber(1),
        };
        let effect = EffectId {
            turn: TurnNumber(1),
            step: StepNumber(1),
            place: 0,
        };
        let call = CallName { agent, effect };
        Need::Send(Attempt { call, number: 1 })
    }

    /// Goes round while there is room, and returns what went out.
    fn go_out(lines: &mut Lines, mut room: usize) -> Vec<Need> {
        let mut out = Vec::new();
        let take = |_: &Keeper, need| {
            if room == 0 {
                return Ok(Turn::Blocked);
            }
            room -= 1;
            out.push(need);
            Ok(Turn::Taken)
        };
        lines.go_round(take).unwrap();
        out
    }

    #[test]
    fn lines_take_turns_however_long_they_are() {
        let mut lines = Lines::default();
        for agent in 0..10 {
            lines.add(keeper("busy"), need(agent));
        }
        lines.add(keeper("quiet"), need(100));
        assert_eq!(go_out(&mut lines, 1), [need(0)]);
        assert_eq!(go_out(&mut lines, 1), [need(100)]);
        lines.add(keeper("quiet"), need(101));
        assert_eq!(go_out(&mut lines, 3), [need(1), need(101), need(2)]);
        assert_eq!(go_out(&mut lines, 100).len(), 7);
        assert!(lines.needs.is_empty() && lines.turns.is_empty());
    }

    #[test]
    fn whatever_waits_already_gets_no_second_place() {
        let mut lines = Lines::default();
        for _ in 0..3 {
            for agent in 0..3 {
                lines.add(keeper("tool"), need(agent));
            }
            // Its tool has another key by now, or it had its turn before.
            lines.add(keeper("another"), need(1));
            lines.add_first(keeper("tool"), need(2));
        }
        assert_eq!(go_out(&mut lines, 1), [need(0)]);
        // Once it is out, it may need another turn.
        lines.add_first(keeper("tool"), need(0));
        assert_eq!(go_out(&mut lines, 10), [need(0), need(1), need(2)]);
        assert!(lines.waiting.is_empty() && lines.needs.is_empty());
    }

    #[test]
    fn a_line_that_is_paused_waits_and_no_other() {
        let mut lines = Lines::default();
        lines.add(keeper("paused"), need(1));
        lines.add(keeper("other"), need(2));
        let until = Instant::now() + Duration::from_millis(100);
        lines.pause(keeper("paused"), until);
        // The longest pause counts.
        lines.pause(keeper("paused"), Instant::now());
        assert_eq!(go_out(&mut lines, 10), [need(2)]);
        std::thread::sleep(until.saturating_duration_since(Instant::now()));
        assert_eq!(go_out(&mut lines, 10), [need(1)]);
    }

    #[test]
    fn a_parked_line_has_no_turns_until_its_owner_has_a_gateway() {
        let mut lines = Lines::default();
        lines.add(keeper("tool"), need(1));
        lines.add(keeper("tool"), need(2));
        lines.add(keeper("another"), need(3));
        let mut turns = 0;
        for _ in 0..3 {
            let park = |_: &Keeper, _| {
                turns += 1;
                Ok(Turn::Parked)
            };
            lines.go_round(park).unwrap();
            // It waits with the others.
            lines.add(keeper("tool"), need(4));
        }
        assert_eq!(turns, 2);
        let firsts = lines.firsts(BoundaryId(1), |it| Ok(it == need(1)));
        assert_eq!(firsts.unwrap(), [need(3), need(2)]);
        assert_eq!(lines.firsts(BoundaryId(2), |_| Ok(false)).unwrap(), []);
        lines.go_on(BoundaryId(2));
        assert_eq!(go_out(&mut lines, 10), []);
        lines.go_on(BoundaryId(1));
        assert_eq!(go_out(&mut lines, 10), [need(3), need(2), need(4)]);
        assert!(lines.waiting.is_empty() && lines.needs.is_empty());
    }

    #[test]
    fn what_another_owner_keeps_by_now_waits_in_its_line() {
        let mut lines = Lines::default();
        lines.add(keeper("tool"), need(1));
        let mut turns = Vec::new();
        let take = |own: &Keeper, _| {
            turns.push(own.clone());
            Ok(if *own == keeper("tool") {
                Turn::Moved(keeper("another"))
            } else {
                Turn::Taken
            })
        };
        lines.go_round(take).unwrap();
        assert_eq!(turns, ["tool", "another"].map(keeper));
        assert!(lines.waiting.is_empty() && lines.needs.is_empty());
    }
}
