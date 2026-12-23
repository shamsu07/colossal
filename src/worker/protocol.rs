//! The frames between a node and a worker, in the encoding of `record`. A request is a kind byte
//! and its body. An answer is the attempt it answers, then the step's outcome or [`DIVERGED`].

use crate::agent::{Event, Job, Output, Response, State, Status, Step};
use crate::record::{self, Reader, put_bytes};
use crate::{Error, Result};

pub(super) const MAX_REQUEST: usize = 64 << 20;
pub(super) const MAX_ANSWER: usize = 8 << 20;

/// A request that sends the worker a template, which later requests name by the order they came.
pub(super) const LOAD: u8 = 0;
/// A request to run a step, answered with its outcome.
pub(super) const RUN: u8 = 1;
/// Takes the place of an outcome's status byte.
const DIVERGED: u8 = 3;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Reply {
    Outcome(Status, Vec<Output>),
    Diverged,
}

/// What a `RUN` request holds after its attempt.
pub(super) struct Run {
    pub(super) template: u64,
    pub(super) state: State,
    pub(super) event: Event,
    pub(super) replay: Vec<Step>,
    pub(super) response: Option<Response>,
    pub(super) time: i64,
    pub(super) seed: [u8; 32],
}

pub(super) fn encode_load(wasm: &[u8]) -> Vec<u8> {
    let mut load = vec![LOAD];
    put_bytes(&mut load, wasm);
    load
}

/// `None` if the request would exceed [`MAX_REQUEST`].
pub(super) fn encode_run(attempt: u64, template: usize, job: &Job) -> Option<Vec<u8>> {
    let mut run = vec![RUN];
    run.extend(attempt.to_le_bytes());
    run.extend((template as u64).to_le_bytes());
    run.extend((job.state.len() as u64).to_le_bytes());
    for (key, value) in &job.state {
        put_bytes(&mut run, key.as_bytes());
        put_bytes(&mut run, value.as_bytes());
        if run.len() > MAX_REQUEST {
            return None;
        }
    }
    record::put_event(&mut run, &job.event);
    run.extend((job.replay.len() as u64).to_le_bytes());
    for step in &job.replay {
        let mut encoded = Vec::new();
        record::encode_step(&mut encoded, step);
        put_bytes(&mut run, &encoded);
        if run.len() > MAX_REQUEST {
            return None;
        }
    }
    record::encode_inputs(&mut run, job.response.as_ref(), job.time, job.seed);
    (run.len() <= MAX_REQUEST).then_some(run)
}

pub(super) fn decode_run(mut request: Reader<'_>) -> Result<Run> {
    let template = request.u64()?;
    let mut state = State::new();
    for _ in 0..request.u64()? {
        state.insert(request.string()?, request.string()?);
    }
    let event = request.event()?;
    let mut replay = Vec::new();
    for _ in 0..request.u64()? {
        replay.push(record::decode_step(Reader(request.bytes()?))?);
    }
    let (response, time, seed) = record::decode_inputs(&mut request)?;
    Ok(Run {
        template,
        state,
        event,
        replay,
        response,
        time,
        seed,
    })
}

pub(super) fn encode_reply(attempt: u64, reply: &Reply) -> Vec<u8> {
    let mut answer = attempt.to_le_bytes().to_vec();
    match reply {
        Reply::Outcome(status, outputs) => record::encode_outcome(&mut answer, *status, outputs),
        Reply::Diverged => answer.push(DIVERGED),
    }
    answer
}

pub(super) fn decode_reply(attempt: u64, answer: &[u8]) -> Result<Reply> {
    let mut reader = Reader(answer);
    if reader.u64()? != attempt {
        return Err(Error::Corrupt("worker: wrong attempt".into()));
    }
    if reader.0 == [DIVERGED] {
        return Ok(Reply::Diverged);
    }
    let (status, outputs) = record::decode_outcome(reader)?;
    Ok(Reply::Outcome(status, outputs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{AgentId, Template, TenantId};

    #[test]
    fn a_request_may_fill_the_frame_limit_and_no_more() {
        let mut job = Job {
            agent: AgentId(1),
            tenant: TenantId(1),
            template: Template::new(b""),
            state: State::new(),
            event: Event::Message(Vec::new()),
            replay: Vec::new(),
            response: None,
            time: 0,
            seed: [0; 32],
        };
        let room = MAX_REQUEST - encode_run(1, 0, &job).unwrap().len();
        job.event = Event::Message(vec![0; room]);
        assert_eq!(encode_run(1, 0, &job).unwrap().len(), MAX_REQUEST);
        job.event = Event::Message(vec![0; room + 1]);
        assert!(encode_run(1, 0, &job).is_none());
    }
}
