//! The world outside of a turn, made up from a seed. Every call gets its answer after a time of its own,
//! so answers come in a random order. Some come after the program gave up on them.

use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::{Rng, SeedableRng};
use sha2::{Digest, Sha256};

use crate::Result;
use crate::program::Input;
use crate::protocol::{Answer, Call, Effect, Event, Handed, Left};
use crate::services::Services;

/// A slow answer takes longer than the agents' tools wait.
const SLOW: i64 = 60_000;

pub(crate) struct World {
    seed: u64,
    now: i64,
    random: ChaCha20Rng,
    left: Left,
    calls: usize,
    services: Services,
    coming: Vec<Coming>,
    wake: Option<i64>,
}

struct Coming {
    at: i64,
    tag: u64,
    answer: Answer,
    is_cancelled: bool,
}

impl World {
    pub(crate) fn new(seed: u64, services: Services) -> Self {
        Self {
            seed,
            now: 1_766_620_800_000,
            random: ChaCha20Rng::seed_from_u64(seed),
            left: Left { cents: 5_000 },
            calls: 0,
            services,
            coming: Vec::new(),
            wake: None,
        }
    }

    /// The step's input for this event, with a time, a seed and limits that nobody could work out again.
    pub(crate) fn input(&mut self, event: &Event) -> Result<Input> {
        self.left.cents = self.left.cents.saturating_sub(self.random.next_u64() % 90);
        let left = self.left;
        Ok(Input {
            time: self.now,
            seed: self.random.next_u64(),
            event: serde_json::to_string(&Handed { left, event })?,
        })
    }

    pub(crate) fn take(&mut self, effects: &[Effect]) -> Result<()> {
        for effect in effects {
            match effect {
                Effect::Call(call) => self.answer(call)?,
                Effect::Cancel { tag } => self.cancel(*tag)?,
                Effect::Timer { at } => self.wake = *at,
                Effect::Set {} | Effect::Delete {} | Effect::Append {} | Effect::Cut {} => {}
            }
        }
        Ok(())
    }

    /// How many answers are still to come.
    pub(crate) fn open(&self) -> usize {
        let open = self.coming.iter().filter(|coming| !coming.is_cancelled);
        open.count()
    }

    /// What happens next, or nothing if nothing is left to happen.
    pub(crate) fn next(&mut self) -> Option<Event> {
        let first = (0..self.coming.len()).min_by_key(|index| {
            let coming = &self.coming[*index];
            (coming.at, coming.tag)
        });
        if let Some(index) = first
            && self.wake.is_none_or(|at| self.coming[index].at <= at)
        {
            let Coming {
                at, tag, answer, ..
            } = self.coming.swap_remove(index);
            self.now = self.now.max(at);
            return Some(Event::Answer { tag, answer });
        }
        self.now = self.now.max(self.wake.take()?);
        Some(Event::Timer {})
    }

    /// The answer depends on all that was asked, so a request that differs shows in what follows.
    fn answer(&mut self, call: &Call) -> Result<()> {
        self.calls += 1;
        let asked = Sha256::new()
            .chain_update(self.seed.to_le_bytes())
            .chain_update(self.calls.to_le_bytes())
            .chain_update(&call.url)
            .chain_update(&call.body)
            .finalize();
        let mut random = ChaCha20Rng::from_seed(asked.into());
        let answer = self.services.answer(call, self.calls, &mut random)?;
        let wait = if random.next_u32().is_multiple_of(12) {
            SLOW
        } else {
            5 + i64::from(random.next_u32() % 8_000)
        };
        self.coming.push(Coming {
            at: self.now + wait,
            tag: call.tag,
            answer,
            is_cancelled: false,
        });
        Ok(())
    }

    /// Half of the answers to cancelled calls were on their way already.
    fn cancel(&mut self, tag: u64) -> Result<()> {
        let is_open = |coming: &Coming| coming.tag == tag && !coming.is_cancelled;
        if !self.coming.iter().any(is_open) {
            return Err(format!("the program cancels call {tag}, which isn't open").into());
        }
        if self.random.next_u32().is_multiple_of(2) {
            self.coming.retain(|coming| coming.tag != tag);
        }
        for coming in &mut self.coming {
            coming.is_cancelled |= coming.tag == tag;
        }
        Ok(())
    }
}
