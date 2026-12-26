//! The rig: throws programs away at every wait, runs them again from their saved answers, and compares.
//!
//! `rig TURNS CALLS AGENT...` prints a line for each agent, with 2 and with 20 calls open at once.
//! `rig kernel TURNS CALLS AGENT...` runs them in the kernel instead, and `rig cost AGENT...` takes
//! the time of a step there.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::time::Instant;
use std::{env, fs, thread};

use crate::program::{Engine, Start, State};
use crate::services::Plan;

mod cost;
mod kernel;
mod program;
mod protocol;
mod services;
mod site;
mod trial;
mod turn;
mod world;

#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

fn main() -> Result<()> {
    // A pool starts its workers with nothing but the size of their memory.
    let arguments: Vec<_> = env::args().skip(1).collect();
    if let [memory] = &arguments[..]
        && memory.parse::<u64>().is_ok()
    {
        return Ok(colossal_worker::serve()?);
    }
    let rig = program::thread().spawn(run)?;
    rig.join().expect("the rig doesn't panic")
}

fn run() -> Result<()> {
    let mut arguments = env::args().skip(1).peekable();
    if arguments.next_if(|argument| argument == "kernel").is_some() {
        return kernel::run(arguments);
    }
    if arguments.next_if(|argument| argument == "cost").is_some() {
        return cost::run(arguments);
    }
    let turns = arguments.next().ok_or("how many turns?")?.parse()?;
    let calls = arguments.next().ok_or("how many calls a turn?")?.parse()?;
    let threads = thread::available_parallelism()?.get();
    let engine = Engine::new(&fs::read(built("engine.wasm"))?)?;
    println!(
        "agent, calls open, turns, events, most open, failed, differences, limits noticed, again, hash"
    );
    for name in arguments {
        let start = timed_start(&engine, &name)?;
        for open in [2, 20] {
            let plan = Plan { open, calls };
            let tally = trial::run(&engine, &start, plan, turns, threads);
            println!(
                "{name}, {open}, {}, {}, {}, {}, {}, {}, {:.1?}, {}",
                tally.turns,
                tally.events,
                tally.most_open,
                tally.failed.len(),
                tally.differences.len(),
                tally.limits_noticed,
                tally.again / u32::try_from(turns)?,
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
fn save(engine: &Engine, name: &str) -> Result<Vec<u8>> {
    let script = |name: &str| fs::read_to_string(built(&format!("{name}.js")));
    engine.save(&[&script("adapter")?, &script(name)?])
}

/// Prints what it costs to make the start of a program, and to begin a program from it.
fn timed_start(engine: &Engine, name: &str) -> Result<Start> {
    let begun = Instant::now();
    let saved = save(engine, name)?;
    let made = begun.elapsed();
    let start = Start::new(&saved)?;
    let begun = Instant::now();
    for _ in 0..100 {
        engine.run(&start, State::default())?;
    }
    println!(
        "{name}: a start of {} KiB, made in {made:.1?}, begun in {:.0?}",
        saved.len() / 1024,
        begun.elapsed() / 100,
    );
    Ok(start)
}

fn built(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../target")
        .join(name)
}
