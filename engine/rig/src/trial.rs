//! A trial: many turns of one agent, each run three times. Once its program stays in memory, once it is
//! thrown away at every wait, and once it is shown a limit that wasn't the one it saw.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;
use sha2::{Digest, Sha256};

use crate::Result;
use crate::program::{self, Engine, Start, State};
use crate::protocol::{Event, Outcome, Status};
use crate::services::{Plan, Services};
use crate::turn::{self, Beginning, Saved, Turn, Waiting};
use crate::world::World;

/// What the turns of a trial came to.
#[derive(Debug, Default)]
pub(crate) struct Tally {
    pub(crate) turns: u64,
    pub(crate) events: usize,
    pub(crate) most_open: usize,
    /// Turns that ended without the program's own result.
    pub(crate) failed: Vec<String>,
    pub(crate) differences: Vec<String>,
    /// Turns in which a changed limit was seen by the program, and so noticed.
    pub(crate) limits_noticed: u64,
    /// How long it took to run the turns again from beginning to end.
    pub(crate) again: Duration,
    /// Over all turns in order, to compare one version of wasmtime with another.
    outcomes: BTreeMap<u64, [u8; 32]>,
}

impl Tally {
    pub(crate) fn hash(&self) -> String {
        let all: Vec<u8> = self.outcomes.values().flatten().copied().collect();
        let hash = Sha256::digest(all);
        format!(
            "{:02x}{:02x}{:02x}{:02x}",
            hash[0], hash[1], hash[2], hash[3]
        )
    }

    fn add(&mut self, other: Self) {
        self.turns += other.turns;
        self.events += other.events;
        self.most_open = self.most_open.max(other.most_open);
        self.failed.extend(other.failed);
        self.differences.extend(other.differences);
        self.limits_noticed += other.limits_noticed;
        self.again += other.again;
        self.outcomes.extend(other.outcomes);
    }
}

/// Runs the turns with seeds from 0 on, on as many threads as are given.
pub(crate) fn run(engine: &Engine, start: &Start, plan: Plan, turns: u64, threads: usize) -> Tally {
    let next = AtomicU64::new(0);
    let work = || {
        let mut tally = Tally::default();
        loop {
            let seed = next.fetch_add(1, Ordering::Relaxed);
            if seed >= turns {
                return tally;
            }
            tally.turns += 1;
            if let Err(error) = one(engine, start, plan, seed, &mut tally) {
                tally.differences.push(format!("turn {seed}: {error}"));
            }
        }
    };
    thread::scope(|scope| {
        let start = |_| {
            program::thread()
                .spawn_scoped(scope, work)
                .expect("the system has room for a few threads")
        };
        let workers: Vec<_> = (0..threads).map(start).collect();
        let mut all = Tally::default();
        for worker in workers {
            all.add(worker.join().expect("a worker doesn't panic"));
        }
        all
    })
}

fn one(engine: &Engine, start: &Start, plan: Plan, seed: u64, tally: &mut Tally) -> Result<()> {
    let message = || Event::Message {
        body: json!({"question": format!("question {seed}"), "stream": seed % 2 == 1, "open": plan.open}),
        values: BTreeMap::new(),
        lists: BTreeMap::new(),
    };
    let state = &State::default();
    let beginning = Beginning {
        engine,
        start,
        state,
    };
    let run = |waiting| {
        let mut world = World::new(seed, Services::new(plan));
        turn::run(beginning, message(), &mut world, waiting)
    };
    let kept = run(Waiting::InMemory)?;
    let again = run(Waiting::ThrownAway)?;
    if let Some(difference) = turn::compare(&kept, &again) {
        return Err(difference.into());
    }
    let begun = Instant::now();
    turn::run_again(&mut beginning.program()?, &kept.saved)?.map_or(Ok(()), Err)?;
    tally.again += begun.elapsed();
    tally.limits_noticed += u64::from(change_a_limit(beginning, seed, &kept)?);

    let outcomes = kept.saved.iter().fold(Sha256::new(), |hash, saved| {
        hash.chain_update(&saved.output.outcome)
    });
    tally.outcomes.insert(seed, outcomes.finalize().into());
    tally.events += kept.saved.len();
    tally.most_open = tally.most_open.max(kept.most_open);
    let failure = match kept.status {
        Status::Done { result: Some(_) } => None,
        Status::Done { result: None } => Some("it has no result".into()),
        Status::Failed { reason } => Some(reason),
        Status::Open => Some("it is still open".into()),
    };
    tally
        .failed
        .extend(failure.map(|reason| format!("turn {seed}: {reason}")));
    Ok(())
}

/// Runs the turn again with one saved limit changed. Says whether that was noticed, which has to be so if
/// the program looked at that limit, and only then.
fn change_a_limit(beginning: Beginning<'_>, seed: u64, turn: &Turn) -> Result<bool> {
    let mut saved = turn.saved.clone();
    let shown = |saved: &Saved| {
        serde_json::from_str::<Outcome>(&saved.output.outcome).map(|outcome| outcome.shown)
    };
    let looks = saved
        .iter()
        .position(|saved| shown(saved).is_ok_and(|shown| shown.is_some()));
    let step = match looks {
        Some(step) if seed.is_multiple_of(2) => step,
        _ => usize::try_from(seed)? % saved.len(),
    };
    let event = &mut saved[step].input.event;
    *event = event.replacen("\"cents\":", "\"cents\":1", 1);
    let mut program = beginning.program()?;
    let noticed = turn::run_again(&mut program, &saved)?;
    let seen = shown(&saved[step])?;
    match (seen, noticed) {
        (Some(_), Some(difference)) if difference.step == step => Ok(true),
        (None, None) => Ok(false),
        (seen, noticed) => {
            Err(format!("changed limit of step {step}: {seen:?}, {noticed:?}").into())
        }
    }
}
