//! Drive the gap between handing a batch to the journal and hearing it synced.

use super::*;

const MEMBERS: [u64; 3] = [1, 2, 3];

fn follower() -> Replica {
    Replica::new(Saved::default(), 2, &MEMBERS, 0).unwrap()
}

fn message(kind: MessageType, term: u64) -> Message {
    let mut message = Message {
        from: 1,
        to: 2,
        term,
        ..Message::default()
    };
    message.set_msg_type(kind);
    message
}

fn append(replica: &mut Replica, index: u64, term: u64, commit: u64) {
    let mut request = message(MessageType::MsgAppend, term);
    request.index = index - 1;
    request.log_term = if index == 1 { 0 } else { term };
    request.commit = commit;
    request.entries.push(Entry {
        index,
        term,
        ..Entry::default()
    });
    replica.receive(request).unwrap();
    assert!(replica.advance().is_empty());
    assert!(replica.take_messages(false).is_empty());
}

fn submit(replica: &mut Replica) {
    assert!(!replica.take_writes().is_empty());
}

fn finish(replica: &mut Replica) -> Vec<(u64, u64)> {
    replica.persisted();
    replica.advance();
    replica
        .take_messages(false)
        .into_iter()
        .map(|reply| {
            assert_eq!(reply.msg_type(), MessageType::MsgAppendResponse);
            assert!(!reply.reject);
            (reply.term, reply.index)
        })
        .collect()
}

#[test]
fn a_sync_releases_only_its_own_appends() {
    let mut replica = follower();
    append(&mut replica, 1, 1, 1);
    submit(&mut replica);
    append(&mut replica, 2, 1, 2);
    assert_eq!(replica.applied(), 0);
    assert_eq!(finish(&mut replica), [(1, 1)]);
    assert_eq!(replica.applied(), 1);
    submit(&mut replica);
    assert_eq!(finish(&mut replica), [(1, 2)]);
    assert_eq!(replica.applied(), 2);
}

#[test]
fn batches_in_flight_each_release_what_waits_for_them() {
    let mut replica = follower();
    append(&mut replica, 1, 1, 1);
    submit(&mut replica);
    assert_eq!(finish(&mut replica), [(1, 1)]);
    append(&mut replica, 2, 1, 2);
    submit(&mut replica);
    replica.cover(1);
    replica.compact(1, Vec::new()).unwrap();
    submit(&mut replica);
    append(&mut replica, 3, 1, 3);
    submit(&mut replica);
    append(&mut replica, 4, 1, 4);

    assert_eq!(finish(&mut replica), [(1, 2)]);
    assert_eq!((replica.applied(), replica.durable_start()), (2, 0));
    assert!(finish(&mut replica).is_empty());
    assert_eq!((replica.applied(), replica.durable_start()), (2, 1));
    assert_eq!(finish(&mut replica), [(1, 3)]);
    assert!(replica.queued_for_disk());
    submit(&mut replica);
    assert_eq!(finish(&mut replica), [(1, 4)]);
    assert_eq!(replica.applied(), 4);
}

#[test]
fn a_heartbeat_waits_for_the_append_without_needing_a_second_sync() {
    let mut replica = follower();
    append(&mut replica, 1, 1, 0);
    submit(&mut replica);
    let mut heartbeat = message(MessageType::MsgHeartbeat, 1);
    heartbeat.commit = 1;
    heartbeat.context = b"read".to_vec();
    replica.receive(heartbeat).unwrap();
    assert!(replica.advance().is_empty());
    assert!(replica.take_messages(false).is_empty());
    replica.persisted();
    replica.advance();
    let replies = replica.take_messages(false);
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0].msg_type(), MessageType::MsgAppendResponse);
    assert_eq!(replies[1].msg_type(), MessageType::MsgHeartbeatResponse);
    assert_eq!(replies[1].context, b"read");
    assert_eq!(replica.applied(), 1);
    assert!(replica.take_writes().is_empty());
}

#[test]
fn an_old_sync_cannot_make_a_higher_term_replacement_durable() {
    let mut replica = follower();
    append(&mut replica, 1, 1, 0);
    submit(&mut replica);
    append(&mut replica, 1, 2, 1);
    let replies = finish(&mut replica);
    assert!(replies.iter().all(|&reply| reply == (1, 1)));
    assert_eq!(replica.applied(), 0);
    submit(&mut replica);
    assert_eq!(finish(&mut replica), [(2, 1)]);
    assert_eq!(replica.applied(), 1);
}

#[test]
fn compaction_alone_cannot_acknowledge_a_later_ready() {
    let mut replica = follower();
    append(&mut replica, 1, 1, 1);
    submit(&mut replica);
    assert_eq!(finish(&mut replica), [(1, 1)]);
    replica.cover(1);
    replica.compact(1, Vec::new()).unwrap();
    assert!(matches!(
        replica.take_writes().as_slice(),
        [Write::Compact(..)]
    ));
    append(&mut replica, 2, 1, 2);
    assert_eq!((replica.snapshot().0, replica.durable_start()), (1, 0));
    assert!(finish(&mut replica).is_empty());
    assert_eq!(replica.durable_start(), 1);
    assert_eq!(replica.applied(), 1);
    submit(&mut replica);
    assert_eq!(finish(&mut replica), [(1, 2)]);
    assert_eq!(replica.applied(), 2);
}

#[test]
fn a_pending_snapshot_keeps_its_own_durability_boundary() {
    let mut replica = follower();
    append(&mut replica, 1, 1, 0);
    submit(&mut replica);
    let mut request = message(MessageType::MsgSnapshot, 2);
    request.snapshot = Some(Snapshot {
        data: Vec::new(),
        metadata: Some(SnapshotMetadata {
            conf_state: Some(ConfState::from((MEMBERS.to_vec(), vec![]))),
            index: 9,
            term: 2,
        }),
    });
    replica.receive(request).unwrap();
    replica.advance();
    assert!(replica.restoring());
    assert!(replica.take_messages(false).is_empty());
    assert!(finish(&mut replica).iter().all(|&(term, _)| term == 1));
    assert!(replica.restoring());
    assert_eq!(replica.applied(), 0);
    submit(&mut replica);
    assert_eq!(finish(&mut replica), [(2, 9)]);
    assert!(!replica.restoring());
    assert_eq!(replica.applied(), 9);
}

/// Node 2, just elected by node 1, with its first entry on the way to its disk.
fn elected() -> Replica {
    let mut leader = follower();
    leader.campaign().unwrap();
    leader.advance();
    submit(&mut leader);
    leader.persisted();
    leader.advance();
    leader.take_messages(false);
    let term = leader.term();
    leader
        .receive(message(MessageType::MsgRequestVoteResponse, term))
        .unwrap();
    leader.advance();
    assert!(leader.is_leader());
    submit(&mut leader);
    leader
}

#[test]
fn a_leader_sends_one_window_of_appends_ahead_of_the_answers() {
    let mut leader = elected();
    leader.take_messages(false);
    let mut reply = message(MessageType::MsgAppendResponse, leader.term());
    reply.index = 1;
    leader.receive(reply).unwrap();
    for _ in 0..2 * WINDOW {
        leader.propose(vec![7; 1 << 20]).unwrap();
        leader.advance();
    }
    let appends = leader.take_messages(false);
    let sent = appends
        .iter()
        .filter(|m| m.to == 1 && !m.entries.is_empty());
    assert_eq!(sent.count(), WINDOW);
}

#[test]
fn a_new_leader_waits_for_local_application_even_if_both_peers_ack() {
    let mut leader = elected();
    let term = leader.term();
    // The leader's first entry in this term is replicated before its own sync.
    let appends = leader.take_messages(false);
    for peer in [1, 3] {
        let append = appends
            .iter()
            .find(|m| m.to == peer && !m.entries.is_empty())
            .unwrap();
        let mut reply = message(MessageType::MsgAppendResponse, term);
        reply.from = peer;
        reply.index = append.entries.last().unwrap().index;
        leader.receive(reply).unwrap();
        leader.advance();
    }
    assert_eq!(leader.commit_index(), 1);
    assert_eq!(leader.applied(), 0);
    assert!(!leader.can_serve());
    leader.persisted();
    leader.advance();
    assert_eq!(leader.applied(), 1);
    assert!(leader.can_serve());
}

#[test]
fn an_earlier_append_sync_cannot_grant_a_later_vote() {
    let mut replica = follower();
    append(&mut replica, 1, 1, 0);
    submit(&mut replica);
    let mut vote = message(MessageType::MsgRequestVote, 2);
    vote.index = 1;
    vote.log_term = 1;
    vote.context = b"CampaignTransfer".to_vec();
    replica.receive(vote).unwrap();
    assert!(replica.advance().is_empty());
    assert!(replica.take_messages(false).is_empty());
    assert!(finish(&mut replica).iter().all(|&(term, _)| term == 1));
    submit(&mut replica);
    replica.persisted();
    replica.advance();
    let replies = replica.take_messages(false);
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].msg_type(), MessageType::MsgRequestVoteResponse);
    assert_eq!(replies[0].term, 2);
    assert!(!replies[0].reject);
}
