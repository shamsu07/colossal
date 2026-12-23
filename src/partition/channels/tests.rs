use super::*;

#[test]
fn the_channel_charge_survives_a_snapshot_until_each_letter_is_retired() {
    let here = Partition::of(AgentId(0), 1);
    let agent = AgentId(2);
    let there = Partition::of(agent, 1);
    let mut channels = Channels::new(here);
    let tenant = TenantId(1);
    let letter = Letter::Sent {
        sender: AgentId(0),
        handle: Handle(1),
        message: vec![0; 64 << 10],
    };
    let cost = envelope(letter.message());
    assert!(
        channels
            .send(tenant, agent, tenant, letter.clone())
            .is_some()
    );
    assert!(channels.send(tenant, agent, tenant, letter).is_none());
    channels.bounce(agent, Handle(1), vec![1]);
    let mut restored = Channels::new(here);
    for record in channels.snapshot() {
        restored.restore(record);
    }
    assert_eq!(restored.bytes(), cost * 2 + envelope(&[1]));
    restored.acknowledge(there, 2, &[(tenant, FIRST_CREDIT)]);
    assert_eq!(restored.bytes(), cost);
    restored.acknowledge(there, 3, &[]);
    assert_eq!(restored.bytes(), 0);
}

#[test]
fn messages_are_taken_once_and_in_order() {
    let from = Partition::of(AgentId(0), 1);
    let mut channels = Channels::new(Partition::ALL);
    assert_eq!(channels.admit(from, 2), Admission::Early);
    assert_eq!(channels.admit(from, 1), Admission::Take);
    channels.take(from, 1);
    assert_eq!(channels.admit(from, 1), Admission::Taken { acked: None });
    channels.acked(from, 1);
    assert_eq!(channels.admit(from, 1), Admission::Taken { acked: Some(1) });
    assert_eq!(channels.admit(from, 2), Admission::Take);
}

const SENDER: TenantId = TenantId(1);
const RECEIVER: TenantId = TenantId(2);

/// Channels from partition 0 of 2, and an agent in the other.
fn channels() -> (Channels, AgentId, Partition) {
    let here = Partition::of(AgentId(0), 1);
    let agent = (1..100)
        .map(AgentId)
        .find(|&agent| !here.holds(agent))
        .unwrap();
    (Channels::new(here), agent, Partition::of(agent, 1))
}

fn letter(message: &[u8]) -> Letter {
    Letter::Sent {
        sender: AgentId(0),
        handle: Handle(1),
        message: message.to_vec(),
    }
}

#[test]
fn a_message_is_kept_until_acknowledged() {
    let (mut channels, agent, to) = channels();
    channels.send(SENDER, agent, RECEIVER, letter(b"1"));
    let second = channels.send(SENDER, agent, RECEIVER, letter(b"2"));
    assert!(channels.unacked().next().is_none());
    assert!(!channels.is_new_ack(to, 1, &[]));
    channels.release(to, 1);
    assert_eq!(channels.unacked().count(), 1);
    assert!(!channels.is_new_ack(to, 3, &[]), "never sent");
    assert!(channels.is_new_ack(to, 1, &[]));
    channels.acknowledge(to, 1, &[]);
    assert!(!channels.is_new_ack(to, 1, &[]), "retired already");
    assert!(
        !channels.is_new_ack(to, 0, &[(RECEIVER, 1 << 20)]),
        "older than one taken"
    );
    assert_eq!(channels.lead(), [second.unwrap()]);
}

#[test]
fn messages_wait_for_room_and_go_in_order_once_there_is_some() {
    let (mut channels, agent, to) = channels();
    let first = letter(&vec![0; 64 << 10]);
    assert!(channels.send(SENDER, agent, RECEIVER, first).is_some());
    assert_eq!(channels.send(SENDER, agent, RECEIVER, letter(b"2")), None);
    assert_eq!(channels.send(SENDER, agent, RECEIVER, letter(b"3")), None);
    assert!(channels.must_wait(agent, RECEIVER));
    assert!(
        !channels.must_wait(agent, SENDER),
        "each tenant's credit is its own"
    );
    assert_eq!(channels.held(SENDER), 2 * footprint(b"2"));
    let probe = Mail::Blocked {
        from: channels.here,
        to,
        tenants: vec![RECEIVER],
    };
    assert_eq!(channels.blocked().collect::<Vec<_>>(), [probe]);
    let bounce = channels.bounce(agent, Handle(1), b"back".to_vec());
    assert!(
        matches!(bounce, Mail::Message { seq: 2, .. }),
        "a bounce never waits"
    );

    channels.release(to, 1);
    assert!(channels.acknowledge(to, 1, &[(RECEIVER, 0)]).is_empty());
    assert!(
        !channels.is_new_ack(to, 1, &[(RECEIVER, 0)]),
        "no more room than before"
    );
    assert!(channels.is_new_ack(to, 1, &[(RECEIVER, 1)]));
    let sent = channels.acknowledge(to, 1, &[(RECEIVER, 1)]);
    assert!(
        matches!(&sent[..], [Mail::Message { seq: 3, letter: sent, .. }] if *sent == letter(b"2")),
        "one message goes however big, while any room is left"
    );
    let sent = channels.acknowledge(to, 3, &[(RECEIVER, 1 << 20)]);
    assert!(matches!(&sent[..], [Mail::Message { seq: 4, .. }]));
    assert_eq!(channels.held(SENDER), 0);
    assert_eq!(channels.blocked().count(), 0);
}

#[test]
fn channels_restored_from_a_snapshot_are_the_same() {
    let (mut channels, agent, to) = channels();
    channels.send(SENDER, agent, RECEIVER, letter(b"1"));
    channels.send(SENDER, agent, RECEIVER, letter(&vec![0; 64 << 10]));
    channels.send(SENDER, agent, RECEIVER, letter(b"held"));
    channels.bounce(agent, Handle(1), b"back".to_vec());
    channels.acknowledge(to, 1, &[(RECEIVER, 0)]);
    channels.take(to, 5);

    let mut restored = Channels::new(channels.here);
    for record in channels.snapshot() {
        restored.restore(record);
    }
    assert_eq!(format!("{restored:?}"), format!("{channels:?}"));
}
