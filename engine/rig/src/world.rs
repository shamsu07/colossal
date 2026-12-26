//! The world outside of a turn, made up from a seed. Every wait ends after a time of its own, so
//! answers come in a random order. Some come after the program gave up on them.

use colossal_worker::Wait;
use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::{Rng, SeedableRng};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::Result;
use crate::program::Input;
use crate::protocol::{Answer, Beginning, Call, Effect, Event, Handed, Left};
use crate::services::Services;

/// A slow answer takes longer than the agents' tools wait.
const SLOW: i64 = 60_000;
/// One in a hundred of a dollar.
const CENT: u64 = 10_000_000;
/// What each step is said to have run, of the second that a turn has.
const RAN: u64 = 5_000;

pub(crate) struct World {
    seed: u64,
    now: i64,
    random: ChaCha20Rng,
    left: Left,
    calls: usize,
    services: Services,
    coming: Vec<Coming>,
}

struct Coming {
    at: i64,
    event: Event,
    /// What it ends, unless the program stopped waiting.
    wait: Option<Wait>,
}

impl World {
    pub(crate) fn new(seed: u64, services: Services) -> Self {
        Self {
            seed,
            now: 1_766_620_800_000,
            random: ChaCha20Rng::seed_from_u64(seed),
            left: Left {
                money: 5_000 * CENT,
                time: 1_000_000,
            },
            calls: 0,
            services,
            coming: Vec::new(),
        }
    }

    /// The step's input for this event, with a time, a seed and limits that nobody could work out again.
    pub(crate) fn input(&mut self, turn: Option<&Beginning>, event: &Event) -> Result<Input> {
        let spent = self.random.next_u64() % 90 * CENT;
        self.left.money = self.left.money.saturating_sub(spent);
        let left = self.left;
        self.left.time = left.time.saturating_sub(RAN);
        Ok(Input {
            time: self.now,
            seed: self.random.next_u64(),
            event: serde_json::to_string(&Handed { left, turn, event })?,
        })
    }

    pub(crate) fn take(&mut self, effects: Vec<Effect>) -> Result<()> {
        for effect in effects {
            match effect {
                Effect::Call(call) => self.answer(&call)?,
                Effect::Ask {
                    tag,
                    question,
                    deadline,
                } => {
                    let answer = Answer::Said {
                        from: None,
                        body: question,
                    };
                    self.come(self.now + 1_000, Wait::Ask(tag.clone()), answer);
                    let late = Answer::Lost {
                        error: "nobody said anything in time".into(),
                        code: "timedOut",
                    };
                    self.come(deadline, Wait::Ask(tag), late);
                }
                Effect::Receive { tag } => {
                    let message = Answer::Said {
                        from: Some(json!({"caller": "7"})),
                        body: json!("and then?"),
                    };
                    self.come(self.now + 500, Wait::Receive(tag), message);
                }
                Effect::Timer { tag, at } => self.come(at, Wait::Timer(tag), Answer::Rang {}),
                Effect::Cancel(wait) => self.cancel(&wait)?,
                Effect::Send { to } => self.coming.push(Coming {
                    at: self.now,
                    event: Event::Returned { to },
                    wait: None,
                }),
                Effect::Make {}
                | Effect::End {}
                | Effect::Set {}
                | Effect::Delete {}
                | Effect::Append {}
                | Effect::Cut {} => {}
            }
        }
        Ok(())
    }

    /// How many calls wait for their answers.
    pub(crate) fn open(&self) -> usize {
        let calls = self.coming.iter().filter(|coming| {
            let wait = coming.wait.as_ref();
            wait.is_some_and(|wait| matches!(wait, Wait::Call(_)))
        });
        calls.count()
    }

    /// What happens next, or nothing if nothing is left to happen.
    pub(crate) fn next(&mut self) -> Option<Event> {
        let first = (0..self.coming.len()).min_by_key(|index| self.coming[*index].at)?;
        let Coming { at, event, wait } = self.coming.remove(first);
        // A wait ends once.
        if wait.is_some() {
            self.coming.retain(|coming| coming.wait != wait);
        }
        self.now = self.now.max(at);
        Some(event)
    }

    fn come(&mut self, at: i64, wait: Wait, answer: Answer) {
        self.coming.push(Coming {
            at,
            event: Event::end(wait.clone(), answer),
            wait: Some(wait),
        });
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
        self.come(self.now + wait, Wait::Call(call.tag.clone()), answer);
        Ok(())
    }

    /// Half of the ends of cancelled waits were on their way already.
    fn cancel(&mut self, wait: &Wait) -> Result<()> {
        let is_it = |coming: &Coming| coming.wait.as_ref() == Some(wait);
        if !self.coming.iter().any(is_it) {
            return Err(format!("the program cancels {wait:?}, which isn't open").into());
        }
        if self.random.next_u32().is_multiple_of(2) {
            self.coming.retain(|coming| !is_it(coming));
        }
        for coming in &mut self.coming {
            if coming.wait.as_ref() == Some(wait) {
                coming.wait = None;
            }
        }
        Ok(())
    }
}
