//! Agents in different partitions, each held by a Raft group of its own, messaging each other.

use std::slice;

use super::*;

/// Two partitions, each a lone node with a journal of its own: the relay in one, the counter in
/// the other.
struct Pair {
    dir: tempfile::TempDir,
    relay: AgentId,
    counter: AgentId,
}

impl Pair {
    fn new() -> Self {
        let relay = AgentId(1);
        let counter = (2..100)
            .map(AgentId)
            .find(|&id| !Partition::of(relay, 1).holds(id))
            .unwrap();
        Self {
            dir: tempfile::tempdir().unwrap(),
            relay,
            counter,
        }
    }

    /// Opens, or reopens, the partition that holds `agent`, with `wasm` as that agent.
    fn open(&self, agent: AgentId, wasm: &[u8]) -> Runner {
        let path = self.dir.path().join(agent.0.to_string());
        let partition = Partition::of(agent, 1);
        let mut runtime = Runtime::open(&path, partition, 1, &[1]).unwrap();
        runtime.campaign().unwrap();
        runtime.add(agent, TENANT, &Template::new(wasm)).unwrap();
        Runner::new(runtime, WORKER)
    }

    /// Has the relay forward an increment to the counter, and returns the mail that leaves.
    fn forward_increment(&self, sender: &mut Runner) -> Vec<Mail> {
        let handle = sender.grant(self.relay, self.counter, TENANT).unwrap();
        self.forward(sender, handle, b"increment")
    }

    /// Has the relay send `message` through `handle`, and returns the mail that leaves.
    fn forward(&self, sender: &mut Runner, handle: Handle, message: &[u8]) -> Vec<Mail> {
        sender.send(self.relay, &forward(handle, message)).unwrap();
        assert!(sender.run().unwrap().is_empty());
        sender.take_mail()
    }

    /// Has the relay send the counter 64 KiB, which spends the credit a partition starts with
    /// for the counter's tenant. Returns the handle it sent through, and the mail that leaves.
    fn spend_first_credit(&self, sender: &mut Runner) -> (Handle, Mail) {
        let handle = sender.grant(self.relay, self.counter, TENANT).unwrap();
        let mut sent = self.forward(sender, handle, "x".repeat(64 << 10).as_bytes());
        assert_eq!(sent.len(), 1);
        (handle, sent.remove(0))
    }

    fn ack(&self, through: u64) -> Mail {
        Mail::Ack {
            from: Partition::of(self.counter, 1),
            to: Partition::of(self.relay, 1),
            through,
            rooms: Vec::new(),
        }
    }
}

/// `mail` without the rooms its acknowledgements report.
fn without_rooms(mail: Vec<Mail>) -> Vec<Mail> {
    let strip = |mail| match mail {
        Mail::Ack {
            from, to, through, ..
        } => Mail::Ack {
            from,
            to,
            through,
            rooms: Vec::new(),
        },
        Mail::Message { .. } | Mail::Blocked { .. } => mail,
    };
    mail.into_iter().map(strip).collect()
}

#[test]
fn a_message_to_another_partition_becomes_one_event() {
    let pair = Pair::new();
    let relay = relay();
    let mut sender = pair.open(pair.relay, &relay);
    let mut receiver = pair.open(pair.counter, COUNTER);
    assert!(matches!(
        sender.send(pair.counter, b"increment"),
        Err(Error::WrongPartition)
    ));

    let sent = pair.forward_increment(&mut sender);
    assert_eq!(sent.len(), 1);
    receiver.deliver(sent[0].clone()).unwrap();
    receiver.deliver(sent[0].clone()).unwrap();
    assert!(
        receiver.take_mail().is_empty(),
        "acknowledged only once it commits"
    );
    let call = amount_call(&mut receiver, pair.counter);
    assert_eq!(without_rooms(receiver.take_mail()), [pair.ack(1)]);
    receiver.deliver(sent[0].clone()).unwrap();
    assert_eq!(
        without_rooms(receiver.take_mail()),
        [pair.ack(1)],
        "a copy that arrives after the first commits is acknowledged again"
    );
    receiver.resume(&call, b"1").unwrap();
    assert!(
        receiver.run().unwrap().is_empty(),
        "a second event would ask again"
    );
    assert_eq!(count(&receiver, pair.counter), Some("1".into()));

    sender.deliver(pair.ack(1)).unwrap();
    sender.run().unwrap();
    drop(sender);
    let mut sender = pair.open(pair.relay, &relay);
    assert!(
        sender.take_mail().is_empty(),
        "acknowledged, so not sent again"
    );
}

#[test]
fn mail_survives_restarts_on_both_sides() {
    let pair = Pair::new();
    let relay = relay();
    let mut sender = pair.open(pair.relay, &relay);
    let mut receiver = pair.open(pair.counter, COUNTER);
    let sent = pair.forward_increment(&mut sender);

    drop(sender);
    let mut sender = pair.open(pair.relay, &relay);
    assert_eq!(
        sender.take_mail(),
        sent,
        "unacknowledged, so sent again under the same number"
    );
    for mail in [&sent[0], &sent[0]] {
        receiver.deliver(mail.clone()).unwrap();
    }
    amount_call(&mut receiver, pair.counter);

    drop(receiver);
    let mut receiver = pair.open(pair.counter, COUNTER);
    assert_eq!(
        without_rooms(receiver.take_mail()),
        [pair.ack(1)],
        "a new leader acknowledges what was taken"
    );
    receiver.deliver(sent[0].clone()).unwrap();
    assert_eq!(without_rooms(receiver.take_mail()), [pair.ack(1)]);
    let calls = receiver.run().unwrap();
    assert_eq!(calls.len(), 1, "the one invocation still waits on its call");

    sender.deliver(pair.ack(1)).unwrap();
    sender.run().unwrap();
    drop(sender);
    assert!(pair.open(pair.relay, &relay).take_mail().is_empty());
}

#[test]
fn a_message_refused_once_bounces_back_once() {
    let pair = Pair::new();
    let relay = relay();
    let mut sender = pair.open(pair.relay, &relay);
    let mut receiver = pair.open(pair.counter, COUNTER);
    let call = fill_backlog(&mut receiver, pair.counter);
    let sent = pair.forward_increment(&mut sender);

    receiver.deliver(sent[0].clone()).unwrap();
    receiver.deliver(sent[0].clone()).unwrap();
    assert!(receiver.run().unwrap().is_empty());
    let refused = receiver.take_mail();
    let [bounce, ack] = &refused[..] else {
        panic!("{refused:?}");
    };
    assert!(matches!(
        bounce,
        Mail::Message { agent, letter: Letter::Bounced { message, .. }, .. }
            if *agent == pair.relay && message == b"increment"
    ));
    assert!(matches!(
        ack,
        Mail::Ack { through: 1, rooms, .. } if *rooms == [(TENANT, 0)]
    ));

    // The refusal stands once there is room: a copy that comes later is acknowledged again.
    receiver.resume(&call, b"1").unwrap();
    receiver.run().unwrap();
    receiver.deliver(sent[0].clone()).unwrap();
    assert_eq!(without_rooms(receiver.take_mail()), [pair.ack(1)]);

    sender.deliver(bounce.clone()).unwrap();
    sender.deliver(bounce.clone()).unwrap();
    assert!(sender.run().unwrap().is_empty());
    assert_eq!(bounced(&sender, pair.relay), Some("increment".into()));
    let taken = Mail::Ack {
        from: Partition::of(pair.relay, 1),
        to: Partition::of(pair.counter, 1),
        through: 1,
        rooms: Vec::new(),
    };
    assert_eq!(without_rooms(sender.take_mail()), slice::from_ref(&taken));

    drop(receiver);
    let mut receiver = pair.open(pair.counter, COUNTER);
    assert_eq!(
        receiver.take_mail(),
        [pair.ack(1), bounce.clone()],
        "unacknowledged, so the bounce is sent again"
    );
    receiver.deliver(taken).unwrap();
    receiver.run().unwrap();
    drop(receiver);
    let mail = pair.open(pair.counter, COUNTER).take_mail();
    assert_eq!(without_rooms(mail), [pair.ack(1)]);

    // Each partition's history runs again, the relay's from the bounce that came back to it.
    let mut workers = Workers::new(Path::new(WORKER));
    for (agent, wasm, steps) in [(pair.relay, &relay[..], 2), (pair.counter, COUNTER, 3)] {
        let path = pair.dir.path().join(agent.0.to_string());
        let agents = [(agent, TENANT, Template::new(wasm))];
        let partition = Partition::of(agent, 1);
        let replay = replay(&path, partition, &agents, &mut workers).unwrap();
        let outcome = (replay.steps, replay.diverged.len(), replay.gap);
        assert_eq!(outcome, (steps, 0, None), "agent {agent}");
    }
}

#[test]
fn acknowledgements_give_credit_as_messages_are_taken() {
    let pair = Pair::new();
    let relay = relay();
    let mut sender = pair.open(pair.relay, &relay);
    let mut receiver = pair.open(pair.counter, COUNTER);
    let (handle, sent) = pair.spend_first_credit(&mut sender);

    receiver.deliver(sent).unwrap();
    amount_call(&mut receiver, pair.counter);
    for mail in receiver.take_mail() {
        sender.deliver(mail).unwrap();
    }
    sender.run().unwrap();
    let sent = pair.forward(&mut sender, handle, b"increment");
    assert!(
        matches!(&sent[..], [Mail::Message { seq: 2, .. }]),
        "the counter's tenant had room, so the next message goes at once"
    );
}

#[test]
fn a_sender_holds_messages_for_a_full_tenant_until_it_has_room() {
    let pair = Pair::new();
    let relay = relay();
    let mut sender = pair.open(pair.relay, &relay);
    let mut receiver = pair.open(pair.counter, COUNTER);
    let call = fill_backlog(&mut receiver, pair.counter);
    let (handle, sent) = pair.spend_first_credit(&mut sender);

    // The first message is refused, and its acknowledgement says there is no room.
    receiver.deliver(sent).unwrap();
    receiver.run().unwrap();
    for mail in receiver.take_mail() {
        sender.deliver(mail).unwrap();
    }
    sender.run().unwrap();
    assert_eq!(
        bounced(&sender, pair.relay).map(|message| message.len()),
        Some(64 << 10)
    );
    sender.take_mail();
    assert!(pair.forward(&mut sender, handle, b"second").is_empty());
    assert!(pair.forward(&mut sender, handle, b"third").is_empty());

    drop(sender);
    let mut sender = pair.open(pair.relay, &relay);
    assert!(
        matches!(&sender.take_mail()[..], [Mail::Ack { .. }]),
        "held messages stay held"
    );
    sender.resend();
    let probe = sender.take_mail();
    let blocked = Mail::Blocked {
        from: Partition::of(pair.relay, 1),
        to: Partition::of(pair.counter, 1),
        tenants: vec![TENANT],
    };
    assert_eq!(probe, slice::from_ref(&blocked));
    receiver.deliver(blocked.clone()).unwrap();
    let answer = receiver.take_mail();
    assert!(matches!(
        &answer[..],
        [Mail::Ack { through: 1, rooms, .. }] if *rooms == [(TENANT, 0)]
    ));
    sender.deliver(answer[0].clone()).unwrap();
    sender.run().unwrap();
    assert!(sender.take_mail().is_empty(), "still no room");

    // The call's result ends the counter's first invocation, which makes room.
    receiver.resume(&call, b"1").unwrap();
    receiver.run().unwrap();
    receiver.deliver(blocked).unwrap();
    for mail in receiver.take_mail() {
        sender.deliver(mail).unwrap();
    }
    sender.run().unwrap();
    let sent = sender.take_mail();
    let letters: Vec<_> = sent
        .iter()
        .map(|mail| match mail {
            Mail::Message {
                seq,
                letter: Letter::Sent { message, .. },
                ..
            } => (*seq, message.as_slice()),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(letters, [(2, &b"second"[..]), (3, &b"third"[..])]);
    drop(sender);
    let mail = pair.open(pair.relay, &relay).take_mail();
    assert!(
        sent.iter().all(|sent| mail.contains(sent)),
        "a new leader sends them again under the same numbers"
    );
    for mail in sent {
        receiver.deliver(mail).unwrap();
    }
    receiver.run().unwrap();
    assert!(
        matches!(
            &without_rooms(receiver.take_mail())[..],
            [Mail::Ack { through: 2, .. }, Mail::Ack { through: 3, .. }]
        ),
        "taken, not refused"
    );
}

#[test]
fn a_message_that_must_wait_bounces_if_its_senders_tenant_is_full() {
    let pair = Pair::new();
    let relay = relay();
    let mut sender = pair.open(pair.relay, &relay);
    let mut receiver = pair.open(pair.counter, COUNTER);
    fill_backlog(&mut receiver, pair.counter);
    let (handle, sent) = pair.spend_first_credit(&mut sender);
    receiver.deliver(sent).unwrap();
    receiver.run().unwrap();
    let refused = receiver.take_mail();
    let [bounce, ack] = &refused[..] else {
        panic!("{refused:?}");
    };
    sender.deliver(ack.clone()).unwrap();
    sender.run().unwrap();

    // Leave under 64 KiB free. The earlier bounce must be accepted even though a new
    // input of the same size would be refused. It occupies the space the relay needs.
    let hog = (2..1000)
        .map(AgentId)
        .find(|&id| id != pair.relay && Partition::of(pair.relay, 1).holds(id))
        .unwrap();
    sender.add(hog, TENANT, &Template::new(COUNTER)).unwrap();
    sender
        .send(pair.relay, &forward(handle, b"second"))
        .unwrap();
    let event = vec![0; MIB_PAYLOAD - 1024];
    for _ in 0..16 {
        sender.send(hog, &event).unwrap();
    }
    assert!(matches!(
        sender.send(hog, &vec![0; 64 << 10]),
        Err(Error::Busy)
    ));
    sender.deliver(bounce.clone()).unwrap();
    sender.run().unwrap();
    assert_eq!(bounced(&sender, pair.relay), Some("second".into()));
    assert!(
        matches!(&sender.take_mail()[..], [Mail::Ack { through: 1, .. }]),
        "only the acknowledgement for the earlier bounce leaves"
    );
}

#[test]
fn held_messages_count_against_their_senders_tenant() {
    let pair = Pair::new();
    let relay = relay();
    let mut sender = pair.open(pair.relay, &relay);
    let mut receiver = pair.open(pair.counter, COUNTER);
    fill_backlog(&mut receiver, pair.counter);
    let (handle, sent) = pair.spend_first_credit(&mut sender);
    receiver.deliver(sent).unwrap();
    receiver.run().unwrap();
    for mail in receiver.take_mail() {
        sender.deliver(mail).unwrap();
    }
    sender.run().unwrap();
    sender.take_mail();

    let event = forward(handle, &vec![b'x'; MIB_PAYLOAD]);
    let held = (0..32)
        .take_while(|_| {
            let sent = sender.send(pair.relay, &event);
            sent.is_ok() && sender.run().unwrap().is_empty()
        })
        .count();
    // Each held letter takes 1 MiB. Another relay input needs eight more bytes for its
    // handle, so only a plain 1 MiB input fits after 15 letters.
    assert_eq!(held, 15);
    assert!(sender.take_mail().is_empty());
    sender.send(pair.relay, &event[..MIB_PAYLOAD]).unwrap();
    assert!(matches!(sender.send(pair.relay, b""), Err(Error::Busy)));
}
