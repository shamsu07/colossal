//! What a step costs that begins from nothing: `rig cost AGENT...` prints the time from the job to the
//! record, with more and more of its turn to run again.

use std::iter;
use std::time::Duration;

use colossal_core::{Event, Run};

use crate::Result;
use crate::kernel::Trial;
use crate::services::Plan;
use crate::site::Site;

/// How many answers the turn had before.
const ANSWERS: [usize; 3] = [0, 10, 50];
const TIMES: usize = 101;

fn answers(run: &Run) -> usize {
    let events = run.past.iter().flat_map(|(input, _)| &input.events);
    let answers = events.filter(|event| matches!(event, Event::Resolved { .. }));
    answers.count()
}

pub(crate) fn run(agents: impl Iterator<Item = String>) -> Result<()> {
    println!("agent, answers before, median, 9 of 10 within");
    for name in agents {
        let mut site = Site::new()?;
        let plan = Plan { open: 1, calls: 80 };
        let mut trial = Trial::new(&mut site, &name, plan, 1)?;
        for wanted in ANSWERS {
            let run = loop {
                let runs = trial.ready().ok_or("the turn is too short")?;
                match &runs[..] {
                    [run] if answers(run) >= wanted => break run.clone(),
                    _ => trial.round(&runs)?,
                };
            };
            let times = iter::repeat_with(|| trial.time(&run)).take(TIMES);
            let mut times: Vec<Duration> = times.collect::<Result<_>>()?;
            times.sort_unstable();
            let (median, most) = (times[TIMES / 2], times[TIMES * 9 / 10]);
            println!("{name}, {wanted}, {median:.2?}, {most:.2?}");
        }
    }
    Ok(())
}
