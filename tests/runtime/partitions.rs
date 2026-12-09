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
        let handle = sender.grant(self.relay, self.counter).unwrap();
        sender
            .send(self.relay, &forward(handle, b"increment"))
            .unwrap();
        assert!(sender.run().unwrap().is_empty());
        sender.take_mail()
    }

    fn ack(&self, through: u64) -> Mail {
        Mail::Ack {
            from: Partition::of(self.counter, 1),
            to: Partition::of(self.relay, 1),
            through,
        }
    }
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
    assert_eq!(receiver.take_mail(), [pair.ack(1)]);
    receiver.deliver(sent[0].clone()).unwrap();
    assert_eq!(
        receiver.take_mail(),
        [pair.ack(1)],
        "a copy that arrives after the first commits is acknowledged again"
    );
    receiver.resume(&call, b"1").unwrap();
    assert!(
        receiver.run().unwrap().is_empty(),
        "a second event would ask again"
    );
    assert_eq!(count(&receiver, pair.counter), Some("1"));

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
        receiver.take_mail(),
        [pair.ack(1)],
        "a new leader acknowledges what was taken"
    );
    receiver.deliver(sent[0].clone()).unwrap();
    assert_eq!(receiver.take_mail(), [pair.ack(1)]);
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
    assert_eq!(refused.len(), 2);
    assert_eq!(refused[0], pair.ack(1));
    assert!(matches!(
        &refused[1],
        Mail::Message { agent, letter: Letter::Bounced { message, .. }, .. }
            if *agent == pair.relay && message == b"increment"
    ));

    // The refusal stands once there is room: a copy that comes later is acknowledged again.
    receiver.resume(&call, b"1").unwrap();
    receiver.run().unwrap();
    receiver.deliver(sent[0].clone()).unwrap();
    assert_eq!(receiver.take_mail(), [pair.ack(1)]);

    let bounce = refused[1].clone();
    sender.deliver(bounce.clone()).unwrap();
    sender.deliver(bounce.clone()).unwrap();
    assert!(sender.run().unwrap().is_empty());
    assert_eq!(bounced(&sender, pair.relay), Some("increment"));
    let taken = Mail::Ack {
        from: Partition::of(pair.relay, 1),
        to: Partition::of(pair.counter, 1),
        through: 1,
    };
    assert_eq!(sender.take_mail(), slice::from_ref(&taken));

    drop(receiver);
    let mut receiver = pair.open(pair.counter, COUNTER);
    assert_eq!(
        receiver.take_mail(),
        refused,
        "unacknowledged, so the bounce is sent again"
    );
    receiver.deliver(taken).unwrap();
    receiver.run().unwrap();
    drop(receiver);
    assert_eq!(pair.open(pair.counter, COUNTER).take_mail(), [pair.ack(1)]);
}
