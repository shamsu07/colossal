use super::*;

#[test]
fn a_binding_to_an_earlier_profile_cannot_run_with_different_limits() {
    for profile in 1..=2 {
        let old: [u8; 32] = Sha256::new()
            .chain_update(format!("colossal/wasmtime-51.0.1/profile-{profile}\0"))
            .chain_update(b"module")
            .finalize()
            .into();
        assert_ne!(Template::new(b"module").revision(), old);
    }
}

fn agent() -> Agent {
    let mut agent = Agent::new(AgentId(1), TenantId(1), Template::new(b""));
    agent.grant(Handle(7), AgentId(2), TenantId(2));
    agent.queue(Event::Message(b"go".to_vec()));
    agent
}

#[test]
fn a_wait_cannot_grow_history_past_the_worker_request_budget() {
    let mut agent = agent();
    let step = Step {
        response: None,
        time: 0,
        seed: [0; 32],
        status: Status::Waiting,
        outputs: vec![Output::Call(vec![0; 8 << 20])],
    };
    assert!(agent.fits_history(&step));
    agent.settle(step);
    let call = agent.pending_call().unwrap();
    agent.check_waiting(call.id).unwrap();
    agent.respond(Response::Answer(vec![0; 8 << 20]));
    let job = agent.start(|| Ok(State::new())).unwrap().unwrap();
    let answer = job.answer(Status::Waiting, vec![Output::Call(vec![])]);
    let step = agent.finish(answer).unwrap();
    assert!(!agent.fits_history(&step));
}

#[test]
fn the_state_limit_counts_replacements_once() {
    let mut agent = agent();
    let value = "x".repeat(MAX_STATE - FAILED_ROOM - 65);
    let job = agent
        .start(|| Ok(State::from([("a".into(), value)])))
        .unwrap()
        .unwrap();
    let put = |key: &str| Output::Put {
        key: key.into(),
        value: "ok".into(),
    };
    let rejected = job.answer(Status::Done, vec![put("b")]);
    assert_eq!(rejected.status, Status::Failed);
    assert!(rejected.outputs.is_empty());
    assert_eq!(
        job.answer(Status::Done, vec![put("a"), put("b")]).status,
        Status::Done
    );
}

#[test]
fn a_full_state_still_has_room_to_say_that_an_invocation_failed() {
    for status in [Status::Failed, Status::Refused] {
        let mut agent = agent();
        let (_, writes) = agent
            .settle(Step {
                response: None,
                time: i64::MAX,
                seed: [0; 32],
                status,
                outputs: vec![],
            })
            .unwrap();
        let [(key, value)] = writes.iter().collect::<Vec<_>>()[..] else {
            panic!("only the failure is written")
        };
        assert!(pair_footprint(key, value) <= FAILED_ROOM, "{value}");
    }
}

#[test]
fn a_step_that_breaks_the_rules_fails() {
    let call = || Output::Call(b"amount".to_vec());
    let send = |to| Output::Send {
        to: Handle(to),
        message: b"hi".to_vec(),
    };
    let cases = [
        (Status::Waiting, vec![call()], Status::Waiting),
        (Status::Done, vec![send(7)], Status::Done),
        (Status::Done, vec![send(8)], Status::Failed),
        (Status::Waiting, vec![], Status::Failed),
        (Status::Waiting, vec![call(), call()], Status::Failed),
        (
            Status::Waiting,
            vec![call(), Output::Called([0; 32])],
            Status::Failed,
        ),
        (Status::Done, vec![call()], Status::Failed),
    ];
    for (status, outputs, journaled) in cases {
        let case = format!("{status:?} {outputs:?}");
        let mut agent = agent();
        let job = agent.start(|| Ok(State::new())).unwrap().unwrap();
        let step = agent.finish(job.answer(status, outputs)).unwrap();
        assert_eq!(step.status, journaled, "{case}");
    }
}

#[test]
fn an_agent_takes_an_answer_only_for_its_one_step_out() {
    let mut agent = agent();
    agent.queue(Event::Message(b"later".to_vec()));
    let job = agent.start(|| Ok(State::new())).unwrap().unwrap();
    assert!(
        agent.start(|| Ok(State::new())).unwrap().is_none(),
        "one step out at a time"
    );

    let mut stale = job.answer(Status::Done, Vec::new());
    stale.seed[0] ^= 1;
    assert!(agent.finish(stale).is_none());
    let step = agent.finish(job.answer(Status::Done, Vec::new())).unwrap();
    assert!(
        agent.finish(job.answer(Status::Done, Vec::new())).is_none(),
        "answered once"
    );
    agent.settle(step);
    assert_eq!(
        agent.start(|| Ok(State::new())).unwrap().unwrap().event,
        Event::Message(b"later".to_vec())
    );
}

#[test]
fn a_resumed_step_replays_the_invocation_so_far() {
    let mut agent = agent();
    let job = agent.start(|| Ok(State::new())).unwrap().unwrap();
    let calls_out = job.answer(Status::Waiting, vec![Output::Call(b"amount".to_vec())]);
    let step = agent.finish(calls_out).unwrap();
    agent.settle(step);
    let call = agent.pending_call().unwrap();
    agent.respond(Response::Answer(b"1".to_vec()));

    let job = agent.start(|| Ok(State::new())).unwrap().unwrap();
    assert_eq!(job.event, Event::Message(b"go".to_vec()));
    assert_eq!(job.replay.len(), 1);
    assert_eq!(job.response, Some(Response::Answer(b"1".to_vec())));
    assert!(
        matches!(agent.check_waiting(call.id), Err(Error::NotWaiting { .. })),
        "a repeated result can't run the step again"
    );
    let step = agent.finish(job.answer(Status::Done, Vec::new())).unwrap();
    agent.settle(step);
    assert!(agent.pending_call().is_none());
}
