//! Three machines with made-up agents, gateways, people and a provider, on disks that lose power and
//! a network that loses, repeats, delays and cuts off. After every step the rules are checked, and
//! once the faults stop, that all is done.

#![expect(clippy::unwrap_used, reason = "tests may unwrap")]

mod agents;
mod cluster;
mod faults;
mod gateways;
mod machine;
mod network;
mod people;
mod truth;

use std::collections::BTreeMap;
use std::num::NonZero;
use std::thread;

use cluster::Cluster;

/// How many seeds run if nobody says otherwise.
const SEEDS: u64 = 24;

/// Without these, the seeds would prove little.
const EXPECTED: [&str; 28] = [
    "answered",
    "failed",
    "lost",
    "not done",
    "claims",
    "late claims",
    "ticks",
    "stuck",
    "private",
    "packed",
    "decided",
    "put off",
    "rebuilds",
    "other engine",
    "refused",
    "settled",
    "kills",
    "power cuts",
    "lost disks",
    "refilled",
    "leaders crashed between two questions",
    "leaders stopped while another was filled",
    "leaders' disks lost while another was filled",
    "unfit leaders",
    "failures",
    "Checkpoint",
    "Take",
    "Shrink",
];

/// `COLOSSAL_SEED=7` runs that seed alone, and `COLOSSAL_SEEDS=200` runs more of them.
#[test]
fn nothing_is_lost_and_nothing_happens_twice() {
    colossal_log::faults::skip_syncs();
    let number = |name| std::env::var(name).ok().map(|text| text.parse().unwrap());
    let seeds = match number("COLOSSAL_SEED") {
        Some(seed) => seed..seed + 1,
        None => 0..number("COLOSSAL_SEEDS").unwrap_or(SEEDS),
    };
    let is_enough = seeds.end - seeds.start >= SEEDS;
    let mut all = BTreeMap::new();
    let threads = thread::available_parallelism().map_or(1, NonZero::get);
    let seeds: Vec<_> = seeds.collect();
    for seeds in seeds.chunks(threads) {
        for (what, count) in run(seeds).into_iter().flatten() {
            *all.entry(what).or_insert(0) += count;
        }
    }
    let missing = EXPECTED
        .iter()
        .find(|what| all.get(*what).is_none_or(|count| *count == 0));
    assert!(
        !is_enough || missing.is_none(),
        "no {missing:?} in all seeds"
    );
}

/// Runs each seed on a thread with its name, which a failure shows.
fn run(seeds: &[u64]) -> Vec<BTreeMap<&'static str, u64>> {
    thread::scope(|scope| {
        let runs = seeds.iter().map(|&seed| {
            let thread = thread::Builder::new().name(format!("seed {seed}"));
            let run = move || Cluster::new(seed).run();
            thread.spawn_scoped(scope, run).unwrap()
        });
        let runs: Vec<_> = runs.collect();
        runs.into_iter().map(|run| run.join().unwrap()).collect()
    })
}
