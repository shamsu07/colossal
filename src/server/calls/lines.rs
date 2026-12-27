//! Whose turn it is. Attempts wait here as names only, in a line for each key, and the lines take turns.

use std::collections::{BTreeMap, VecDeque};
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    /// Nor before then.
    BlockedUntil(Instant),
}

#[derive(Debug, Default)]
pub(super) struct Lines {
    needs: BTreeMap<Keeper, VecDeque<Need>>,
    /// Each line once, by when its next turn is.
    turns: VecDeque<Keeper>,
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
    /// The line of this keeper, for something to be put into it.
    pub(super) fn of(&mut self, keeper: Keeper) -> &mut VecDeque<Need> {
        self.needs.entry(keeper).or_insert_with_key(|keeper| {
            self.turns.push_back(keeper.clone());
            VecDeque::new()
        })
    }

    pub(super) fn pause(&mut self, keeper: Keeper, until: Instant) {
        let last = self.pauses.entry(keeper).or_insert(until);
        *last = until.max(*last);
    }

    /// When a line goes on that has to wait until then.
    pub(super) fn due(&self) -> Option<Instant> {
        self.pauses.values().min().copied()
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
                    self.of(keeper.clone()).pop_front();
                    self.turns.push_back(keeper);
                }
                Turn::Blocked => blocked.push_back(keeper),
                Turn::BlockedUntil(then) => {
                    self.pause(keeper.clone(), then);
                    blocked.push_back(keeper);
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
            lines.of(keeper("busy")).push_back(need(agent));
        }
        lines.of(keeper("quiet")).push_back(need(100));
        assert_eq!(go_out(&mut lines, 1), [need(0)]);
        assert_eq!(go_out(&mut lines, 1), [need(100)]);
        lines.of(keeper("quiet")).push_back(need(101));
        assert_eq!(go_out(&mut lines, 3), [need(1), need(101), need(2)]);
        assert_eq!(go_out(&mut lines, 100).len(), 7);
        assert!(lines.needs.is_empty() && lines.turns.is_empty());
    }

    #[test]
    fn a_line_that_is_paused_waits_and_no_other() {
        let mut lines = Lines::default();
        lines.of(keeper("paused")).push_back(need(1));
        lines.of(keeper("other")).push_back(need(2));
        let until = Instant::now() + Duration::from_millis(100);
        lines.pause(keeper("paused"), until);
        // The longest pause counts.
        lines.pause(keeper("paused"), Instant::now());
        assert_eq!(lines.due(), Some(until));
        assert_eq!(go_out(&mut lines, 10), [need(2)]);
        std::thread::sleep(until.saturating_duration_since(Instant::now()));
        assert_eq!(go_out(&mut lines, 10), [need(1)]);
        assert_eq!(lines.due(), None);
    }
}
