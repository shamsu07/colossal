//! The agents' code, and the workers that run it.

use colossal_core::testing::scripts::{done, seen};
use colossal_core::testing::{hash, stranger};
use colossal_core::{Digest, Effect, Input, Micros, Run, StepResult, Time};
use colossal_node::Ran;

/// When the simulated world begins: 26 December 2026, 23:30 UTC, so that a day ends soon.
pub(crate) const START: u64 = 1_798_327_800_000;

/// From then on, agents begin nothing new.
pub(crate) const CALM: u64 = START + 3 * 3_600_000;

fn code(inputs: &[Input]) -> StepResult {
    if inputs[0].given.time >= Time(CALM) {
        return done(seen(&inputs[inputs.len() - 1]));
    }
    let mut result = stranger(inputs);
    if let StepResult::Open(effects) | StepResult::Done { effects, .. } = &mut result {
        for effect in effects {
            if let Effect::Call(call) = effect {
                call.content = all_so_far(inputs);
            }
        }
    }
    result
}

/// As agents tell a model all that was said, each request has the one before it in it.
fn all_so_far(inputs: &[Input]) -> Vec<u8> {
    let events = inputs.iter().flat_map(|input| &input.events);
    let texts = events.map(|event| format!("{event:?}, "));
    texts.collect::<String>().into_bytes()
}

/// Runs the turn's past again, as a worker does that has never seen it, and then the next step.
pub(crate) fn run(run: &Run) -> Ran {
    let mut inputs = Vec::new();
    for (input, saved) in &run.past {
        inputs.push(input.clone());
        let again = digest(&inputs, &code(&inputs));
        assert_eq!(again, *saved, "the turn runs differently");
    }
    inputs.push(run.next.clone());
    let result = code(&inputs);
    Ran::Step {
        events: u32::try_from(run.next.events.len()).unwrap(),
        ran: Micros(1_000),
        digest: digest(&inputs, &result),
        result,
    }
}

fn digest(inputs: &[Input], result: &StepResult) -> Digest {
    let mut digest = [0; 32];
    digest[..8].copy_from_slice(&hash(&(inputs, result)).to_be_bytes());
    Digest(digest)
}
