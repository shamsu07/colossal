use super::*;
use crate::Error;
use crate::agent::{MAX_OUTPUTS, Output, Status};
use crate::partition::Letter;

#[test]
fn a_step_holds_no_more_outputs_than_a_worker_may_return() {
    let mut bytes = Vec::new();
    encode_inputs(&mut bytes, None, 0, [0; 32]);
    let output = Output::Put {
        key: "k".into(),
        value: "v".into(),
    };
    let mut full = bytes.clone();
    let outputs = vec![output.clone(); MAX_OUTPUTS];
    encode_outcome(&mut full, Status::Done, &outputs);
    assert_eq!(decode_step(Reader(&full)).unwrap().outputs, outputs);
    encode_outcome(&mut bytes, Status::Done, &vec![output; MAX_OUTPUTS + 1]);
    assert!(decode_step(Reader(&bytes)).is_err());
}

fn settled_sample() -> Vec<Record> {
    let settled = |by, response| {
        let settled = Settled {
            by,
            time: 1_700_000_000_400_000_000,
            response,
        };
        Record::Agent(AgentId(1), AgentRecord::Settled(settled))
    };
    vec![
        settled(Some(9), Response::Answer(b"1".to_vec())),
        settled(None, Response::Failed("no order".into())),
    ]
}

#[expect(clippy::too_many_lines, reason = "step 3 replaces this")]
fn sample() -> Vec<Record> {
    let waiting = Ran {
        time: 1_700_000_000_000_000_000,
        seed: [7; 32],
        shared: 3,
        status: Status::Waiting,
        outputs: vec![Output::Call(b"amount".to_vec())],
    };
    let done = Ran {
        time: 1_700_000_000_500_000_000,
        seed: [9; 32],
        shared: 0,
        status: Status::Done,
        outputs: vec![
            Output::Put {
                key: "count".into(),
                value: "1".into(),
            },
            Output::Send {
                to: Handle(7),
                message: b"counted".to_vec(),
            },
        ],
    };
    let elsewhere = Partition::of(AgentId(3), 2);
    let mut records = vec![
        Record::Agent(
            AgentId(1),
            AgentRecord::Event(Event::Message(b"increment".to_vec())),
        ),
        Record::Agent(
            AgentId(2),
            AgentRecord::Event(Event::Bounced {
                handle: Handle(7),
                message: b"counted".to_vec(),
            }),
        ),
        Record::Agent(AgentId(1), AgentRecord::Ran(waiting)),
        Record::Agent(
            AgentId(2),
            AgentRecord::Grant {
                handle: Handle(7),
                target: AgentId(1),
                tenant: TenantId(1),
            },
        ),
        Record::Agent(AgentId(2), AgentRecord::Ran(done.clone())),
        Record::Agent(AgentId(2), AgentRecord::Rejected(done)),
        Record::Sent {
            sender: AgentId(2),
            tenant: TenantId(1),
            handle: Handle(8),
            to: AgentId(3),
            to_tenant: TenantId(2),
            message: b"increment".to_vec(),
        },
        Record::Received {
            from: elsewhere,
            seq: 4,
            agent: AgentId(1),
            event: Event::Message(b"increment".to_vec()),
        },
        Record::Refused {
            from: elsewhere,
            seq: 5,
            sender: AgentId(3),
            handle: Handle(9),
            message: b"increment".to_vec(),
        },
        Record::Acked {
            to: elsewhere,
            through: 5,
            rooms: vec![(TenantId(1), 7), (TenantId(2), 0)],
        },
        Record::Input {
            request: RequestId(u128::MAX - 1),
            agent: AgentId(1),
            event: b"increment".to_vec(),
        },
    ];
    records.extend(snapshot_sample(elsewhere));
    records
}

/// Records found only in snapshots.
#[expect(clippy::too_many_lines, reason = "step 3 replaces this")]
fn snapshot_sample(elsewhere: Partition) -> Vec<Record> {
    let step = Step {
        response: Some(Response::Answer(b"1".to_vec())),
        time: 1_700_000_000_500_000_000,
        seed: [9; 32],
        status: Status::Waiting,
        outputs: vec![Output::Called([5; 32])],
    };
    vec![
        Record::Agent(AgentId(1), AgentRecord::Step(step)),
        Record::Agent(
            AgentId(1),
            AgentRecord::State(State::from([("count".into(), "1".into())])),
        ),
        Record::Request {
            request: RequestId(u128::MAX - 1),
            digest: [7; 32],
            handle: Some(Handle(17)),
        },
        Record::Binding(AgentId(1), TenantId(2), [4; 32]),
        Record::Agent(AgentId(1), AgentRecord::Uncertain),
        Record::Agent(
            AgentId(1),
            AgentRecord::Response(Response::Answer(b"done".to_vec())),
        ),
        Record::Agent(
            AgentId(2),
            AgentRecord::Response(Response::Failed("refused".into())),
        ),
        Record::Channel(ChannelRecord::Outbox {
            to: elsewhere,
            acked: 5,
        }),
        Record::Channel(ChannelRecord::Unacked {
            tenant: Some(TenantId(2)),
            agent: AgentId(3),
            letter: Letter::Sent {
                sender: AgentId(2),
                handle: Handle(8),
                message: b"increment".to_vec(),
            },
        }),
        Record::Channel(ChannelRecord::Unacked {
            tenant: None,
            agent: AgentId(3),
            letter: Letter::Bounced {
                handle: Handle(9),
                message: b"increment".to_vec(),
            },
        }),
        Record::Channel(ChannelRecord::Credit {
            to: elsewhere,
            tenant: TenantId(2),
            sent: 300,
            acked: 100,
            limit: 200,
        }),
        Record::Channel(ChannelRecord::Held {
            tenant: TenantId(1),
            agent: AgentId(3),
            to_tenant: TenantId(2),
            letter: Letter::Sent {
                sender: AgentId(2),
                handle: Handle(8),
                message: b"later".to_vec(),
            },
        }),
        Record::Channel(ChannelRecord::Inbox {
            from: elsewhere,
            last: 4,
        }),
    ]
}

fn encode(records: &[Record]) -> Vec<u8> {
    let mut batch = Batch::default();
    for record in records {
        match record {
            Record::Agent(agent, record) => batch.append_agent(*agent, record),
            Record::Binding(agent, tenant, revision) => {
                batch.append_binding(*agent, *tenant, *revision);
            }
            Record::Sent {
                sender,
                tenant,
                handle,
                to,
                to_tenant,
                message,
            } => batch.append_sent((*sender, *tenant), *handle, (*to, *to_tenant), message),
            Record::Received {
                from,
                seq,
                agent,
                event,
            } => batch.append_received(*from, *seq, *agent, event),
            Record::Refused {
                from,
                seq,
                sender,
                handle,
                message,
            } => batch.append_refused(*from, *seq, *sender, *handle, message),
            Record::Acked { to, through, rooms } => batch.append_acked(*to, *through, rooms),
            Record::Input {
                request,
                agent,
                event,
            } => batch.append_input(*request, *agent, event),
            Record::Request {
                request,
                digest,
                handle,
            } => batch.append_request(*request, *digest, *handle),
            Record::Channel(channel) => batch.append_channel(channel),
        }
    }
    batch.into_bytes()
}

#[test]
fn records_decode_as_they_were_encoded() {
    for records in [sample(), settled_sample()] {
        assert_eq!(decode(&encode(&records)).unwrap(), records);
    }
}

/// Journals on disk hold these bytes, so a change here needs a new format version.
#[test]
fn the_encoding_never_changes() {
    let summary = |records: &[Record]| {
        let bytes = encode(records);
        (bytes.len(), crc32fast::hash(&bytes))
    };
    assert_eq!(summary(&sample()), (1326, 3_053_463_924));
    assert_eq!(summary(&settled_sample()), (85, 874_469_585));
}

#[test]
fn a_step_that_an_older_log_rejected_still_reads() {
    let step = Step {
        response: None,
        time: 5,
        seed: [7; 32],
        status: Status::Waiting,
        outputs: vec![Output::Call(b"amount".to_vec())],
    };
    let mut batch = Batch::default();
    batch.append(kind::OLD_REJECTED, |out| {
        put_u64s(out, [1]);
        encode_step(out, &step);
    });
    let refused = AgentRecord::Step(step.refuse());
    let decoded = decode(batch.as_bytes()).unwrap();
    assert_eq!(decoded, [Record::Agent(AgentId(1), refused)]);
}

#[test]
fn a_truncated_record_is_corrupt() {
    let bytes = encode(&sample());
    let result = decode(&bytes[..bytes.len() - 1]);
    assert!(matches!(result, Err(Error::Corrupt(_))));
}
