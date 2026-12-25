//! The rig: throws programs away at every wait, runs them again from their saved answers, and compares.
//!
//! `rig TURNS AGENT...` prints a line for each agent, with 2 and with 20 calls open at once.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::{env, fs, thread};

use crate::program::{Engine, Start};
use crate::services::Plan;

mod image;
mod program;
mod protocol;
mod services;
mod trial;
mod turn;
mod world;

#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

const CALLS: usize = 40;

fn main() -> Result<()> {
    let mut arguments = env::args().skip(1);
    let turns = arguments.next().ok_or("how many turns?")?.parse()?;
    let threads = thread::available_parallelism()?.get().div_ceil(2);
    let engine = Engine::new(&fs::read(built("engine.wasm"))?)?;
    println!(
        "agent, calls open, turns, events, most open, failed, differences, limits noticed, hash"
    );
    for name in arguments {
        let start = load(&engine, &name)?;
        for open in [2, 20] {
            let plan = Plan { open, calls: CALLS };
            let tally = trial::run(&engine, &start, plan, turns, threads);
            println!(
                "{name}, {open}, {}, {}, {}, {}, {}, {}, {}",
                tally.turns,
                tally.events,
                tally.most_open,
                tally.failed.len(),
                tally.differences.len(),
                tally.limits_noticed,
                tally.hash(),
            );
            for example in tally.failed.iter().chain(&tally.differences).take(2) {
                println!("{example}");
            }
        }
    }
    Ok(())
}

/// Makes the start of a program that `build.js` has bundled.
fn load(engine: &Engine, name: &str) -> Result<Start> {
    let script = |name: &str| fs::read_to_string(built(&format!("{name}.js")));
    engine.start(&engine.save(&[&script("adapter")?, &script(name)?])?)
}

fn built(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../target")
        .join(name)
}
