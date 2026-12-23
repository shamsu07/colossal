use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::PermissionsExt;

use super::*;
use crate::agent::{AgentId, Output, State, Step};
use crate::record::{self, put_bytes};
use crate::testing::COUNTER;

fn job(template: &[u8], event: &[u8], replay: Vec<Step>, result: Option<&[u8]>) -> Job {
    Job {
        agent: AgentId(1),
        tenant: TenantId(1),
        template: Template::new(template),
        state: State::new(),
        event: Event::Message(event.to_vec()),
        replay,
        response: result.map(|result| Response::Answer(result.to_vec())),
        time: 0,
        seed: [0; 32],
    }
}

/// Runs the counter's second step, replaying `first`, as a worker would.
fn resume(first: Step) -> Reply {
    let job = job(COUNTER, b"increment", vec![first], Some(b"1"));
    let request = encode_run(1, 0, &job).unwrap();
    let templates = [Some(Compiled::new(COUNTER, 1).unwrap())];
    run(&templates, Reader(&request[9..])).unwrap()
}

fn first_step(request: &[u8]) -> Step {
    Step {
        response: None,
        time: 0,
        seed: [0; 32],
        status: Status::Waiting,
        outputs: vec![Output::Call(request.to_vec())],
    }
}

#[test]
fn a_step_runs_after_its_invocation_replays() {
    let put = Output::Put {
        key: "count".into(),
        value: "1".into(),
    };
    assert_eq!(
        resume(first_step(b"amount")),
        Reply::Outcome(Status::Done, vec![put])
    );
}

#[test]
fn replay_that_diverges_from_the_journal_is_not_a_guest_failure() {
    assert_eq!(resume(first_step(b"something else")), Reply::Diverged);
}

#[test]
fn an_instance_sees_nothing_of_the_one_before_it() {
    // Traps if its memory isn't as the template has it, in the part that is cleared or beyond.
    let wasm = wat::parse_str(
        r#"(module
        (memory (export "memory") 3)
        (func (export "agent_buffer") (param i32) (result i32) (i32.const 0))
        (func (export "agent_step") (result i32)
            (if (i32.or (i32.load (i32.const 1024)) (i32.load (i32.const 131072)))
                (then (unreachable)))
            (i32.store (i32.const 1024) (i32.const 1))
            (i32.store (i32.const 131072) (i32.const 1))
            (i32.const 1)))"#,
    )
    .unwrap();
    let request = encode_run(1, 0, &job(&wasm, b"go", vec![], None)).unwrap();
    let templates = [Some(Compiled::new(&wasm, 1).unwrap())];
    for _ in 0..2 {
        assert_eq!(
            run(&templates, Reader(&request[9..])).unwrap(),
            Reply::Outcome(Status::Done, vec![])
        );
    }
}

/// A stand-in for the worker program, which runs `script`.
fn fake_worker(dir: &Path, script: &str) -> PathBuf {
    let program = dir.join("worker");
    fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    program
}

#[test]
fn a_worker_that_is_slow_to_start_holds_up_no_other() {
    let (slow, quick) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let answer = |attempt| format!("printf '{}'; exec sleep 60", done(attempt));
    let mut workers = Workers::new(&fake_worker(
        slow.path(),
        &format!("sleep 1; {}", answer(1)),
    ));
    workers.cores = 2;
    workers.start(step_for(1, 1)).unwrap();
    workers.program = fake_worker(quick.path(), &answer(2));
    assert_eq!(workers.run(step_for(2, 2)).unwrap().agent, AgentId(2));
    assert_eq!(workers.busy().count(), 1, "the first is still starting");
    while workers.answers.is_empty() {
        workers.wait().unwrap();
    }
    assert_eq!(workers.take_answers()[0].agent, AgentId(1));
}

#[test]
fn workers_that_stop_reading_or_answering_return_a_host_fault_in_time() {
    // More than a pipe holds, so a worker that doesn't read can't take it.
    let job = || job(&vec![0; 1 << 20], b"", Vec::new(), None);
    let dir = tempfile::tempdir().unwrap();
    for script in ["exec sleep 60", "exec cat >/dev/null"] {
        let mut workers = Workers::new(&fake_worker(dir.path(), script));
        workers.step_time = Duration::from_millis(100);
        let started = Instant::now();
        assert!(
            matches!(workers.run(job()), Err(Error::Worker { .. })),
            "{script}"
        );
        assert_eq!(workers.attempt, 2);
        assert!(started.elapsed() < Duration::from_secs(5), "{script}");
        assert!(workers.running.values().all(Vec::is_empty), "{script}");
    }
}

/// An answer that a step finished, as `printf` takes it.
fn done(attempt: u64) -> String {
    let mut outcome = attempt.to_le_bytes().to_vec();
    record::encode_outcome(&mut outcome, Status::Done, &[]);
    let mut frame = Vec::new();
    put_bytes(&mut frame, &outcome);
    frame.iter().fold(String::new(), |mut octal, byte| {
        write!(octal, "\\{byte:03o}").unwrap();
        octal
    })
}

#[test]
fn a_repeated_answer_never_finishes_another_attempt() {
    let dir = tempfile::tempdir().unwrap();
    let script = format!("printf '{0}{0}'; exec sleep 60", done(1));
    let mut workers = Workers::new(&fake_worker(dir.path(), &script));
    assert!(matches!(
        workers.run(job(b"", b"", Vec::new(), None)),
        Err(Error::Worker { .. })
    ));
    let mut answer = 10u64.to_le_bytes().to_vec();
    record::encode_outcome(&mut answer, Status::Done, &[]);
    assert!(decode_reply(11, &answer).is_err());
    assert_eq!(
        decode_reply(10, &answer).unwrap(),
        Reply::Outcome(Status::Done, Vec::new())
    );
}

#[test]
fn warm_dispatch_respects_the_tenant_order_and_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let program = fake_worker(dir.path(), "exec sleep 60");
    let mut workers = Workers::new(&program);
    workers.cores = 1;
    let warm = step_for(2, 2);
    let mut idle = Worker::start(&program).unwrap();
    idle.templates.push(warm.template.clone());
    workers.running.insert(warm.tenant, vec![idle]);
    workers.enqueue(step_for(1, 1)).unwrap();
    workers.enqueue(warm).unwrap();
    workers.dispatch_warm(Instant::now() + SECOND).unwrap();
    assert_eq!(workers.queue.len(), 2, "cold tenant must go first");
    assert_eq!(take(&mut workers.queue, SECOND), 1);
    workers.dispatch_warm(Instant::now()).unwrap();
    assert_eq!(workers.queue.len(), 1);
    workers.dispatch_warm(Instant::now() + SECOND).unwrap();
    assert_eq!(workers.queue.len(), 0);
    assert_eq!(workers.busy().count(), 1);
}

#[test]
fn tenants_keep_their_idle_workers_until_there_are_too_many() {
    let dir = tempfile::tempdir().unwrap();
    let mut workers = Workers::new(&fake_worker(dir.path(), "exec sleep 60"));
    workers.cores = 1;
    let tenants = u64::try_from(MAX_WORKERS).unwrap() + 1;
    for tenant in 1..=tenants {
        workers.start(step_for(tenant, tenant)).unwrap();
        workers.running.get_mut(&TenantId(tenant)).unwrap()[0].out = None;
    }
    assert_eq!(workers.running.len(), MAX_WORKERS);
    assert!(!workers.running.contains_key(&TenantId(1)));
}

#[test]
fn only_a_single_running_step_gets_a_bounded_poll() {
    let dir = tempfile::tempdir().unwrap();
    let mut workers = Workers::new(&fake_worker(dir.path(), "exec sleep 60"));
    let now = Instant::now();
    workers.enqueue(step_for(1, 1)).unwrap();
    assert_eq!(workers.lone_step_deadline(now, now + SECOND), None);
    workers.dispatch().unwrap();
    let now = Instant::now();
    let worker = workers.deadline().unwrap();
    let limit = now + Duration::from_micros(50);
    let batch = now + Duration::from_micros(10);
    assert_eq!(workers.lone_step_deadline(now, now + SECOND), Some(limit));
    assert_eq!(workers.lone_step_deadline(now, batch), Some(batch));
    assert_eq!(workers.lone_step_deadline(now, now), None);
    assert_eq!(
        workers.lone_step_deadline(
            worker.checked_sub(Duration::from_micros(1)).unwrap(),
            worker + SECOND
        ),
        Some(worker)
    );
    assert_eq!(workers.lone_step_deadline(worker, worker + SECOND), None);
    workers.enqueue(step_for(2, 2)).unwrap();
    assert_eq!(workers.lone_step_deadline(now, now + SECOND), None);
}

#[test]
fn cold_starts_and_retries_keep_their_slots_until_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let mut workers = Workers::new(&fake_worker(dir.path(), "exec sleep 60"));
    workers.cores = 1;
    workers.enqueue(step_for(1, 1)).unwrap();
    workers.dispatch_warm(Instant::now() + STEP_TIME).unwrap();
    assert_eq!(workers.attempt, 0);
    assert!(workers.room().fits(TenantId(1)));

    workers.step_time = Duration::ZERO;
    workers.dispatch().unwrap();
    workers.pump().unwrap();
    assert_eq!(workers.retry.len(), 1);
    let now = Instant::now();
    assert_eq!(workers.lone_step_deadline(now, now + SECOND), None);
    assert!(workers.room().fits(TenantId(1)));
    workers.enqueue(step_for(2, 1)).unwrap();
    workers.dispatch_warm(Instant::now() + STEP_TIME).unwrap();
    assert_eq!(workers.attempt, 1);
    assert!(!workers.room().fits(TenantId(1)));

    workers.dispatch().unwrap();
    assert_eq!(workers.attempt, 2);
    assert!(workers.busy().next().unwrap().out.as_ref().unwrap().retry);
    assert_eq!(workers.queue.len(), 1);
}

#[test]
fn a_step_waits_for_a_free_core_whichever_tenant_it_is_for() {
    let dir = tempfile::tempdir().unwrap();
    let mut workers = Workers::new(&fake_worker(dir.path(), "exec sleep 60"));
    workers.cores = 1;
    workers.start(step_for(1, 1)).unwrap();
    workers.start(step_for(2, 2)).unwrap();
    assert_eq!((workers.busy().count(), workers.queue.len()), (1, 1));
}

#[test]
fn a_tenant_whose_steps_fill_its_places_leaves_others_theirs() {
    let dir = tempfile::tempdir().unwrap();
    let mut workers = Workers::new(&fake_worker(dir.path(), "exec sleep 60"));
    workers.cores = 1;
    let steps = u64::try_from(MAX_STEPS).unwrap();
    for step in 0..steps {
        workers.start(step_for(step, step / 2)).unwrap();
        if step % 2 == 1 {
            let more = workers.start(step_for(steps, step / 2));
            assert!(matches!(more, Err(Error::Busy)));
        }
    }
    workers.start(step_for(steps, steps)).unwrap();
    let more = workers.start(step_for(steps + 1, steps));
    assert!(
        matches!(more, Err(Error::Busy)),
        "only its first gets in now"
    );
    assert_eq!(workers.busy().count(), 1);
}

pub(super) const SECOND: Duration = Duration::from_secs(1);

/// A step of `agent`'s, whose tenant is `tenant`.
pub(super) fn step_for(agent: u64, tenant: u64) -> Job {
    Job {
        agent: AgentId(agent),
        tenant: TenantId(tenant),
        ..job(b"", b"", Vec::new(), None)
    }
}

/// Takes the next step from `queue` and runs it for `time` on the only core. Returns its agent.
pub(super) fn take(queue: &mut Queue, time: Duration) -> u64 {
    let job = queue.pop_if(|_| true).unwrap();
    queue.charge(job.tenant, time);
    job.agent.0
}

#[test]
fn a_step_that_hangs_holds_up_no_other() {
    let dir = tempfile::tempdir().unwrap();
    // Each worker answers its first step and never another.
    let script = format!("printf '{}'; exec sleep 60", done(1));
    let mut workers = Workers::new(&fake_worker(dir.path(), &script));
    workers.cores = 2;
    let step = |seed| Job {
        seed: [seed; 32],
        ..job(b"", b"", Vec::new(), None)
    };

    assert_eq!(workers.run(step(1)).unwrap().status, Status::Done);
    workers.start(step(2)).unwrap();
    workers.program = fake_worker(dir.path(), &format!("printf '{}'; exec sleep 60", done(3)));
    assert_eq!(workers.run(step(3)).unwrap().status, Status::Done);
    assert_eq!(
        workers.busy().count(),
        1,
        "the step that hangs is still out"
    );
}
