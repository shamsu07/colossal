//! What a peer may say. raft-rs takes its peers at their word, and panics over some that can't be
//! true. A peer that is broken must not take this node along.

use raft::eraftpb::{EntryType, Message, MessageType};

use super::Replica;

impl Replica {
    /// Whether an honest peer could have sent this to this replica.
    pub(super) fn is_sound(&self, message: &Message) -> bool {
        let raft = &self.node.raft;
        let is_peer = message.from != raft.id && raft.prs().get(message.from).is_some();
        if !is_peer || message.to != raft.id {
            return false;
        }
        let last = raft.raft_log.last_index();
        match message.msg_type() {
            MessageType::MsgAppend => has_sound_entries(message),
            MessageType::MsgHeartbeat => message.commit <= last,
            MessageType::MsgAppendResponse => message.index <= last && message.reject_hint <= last,
            MessageType::MsgSnapshot => {
                let metadata = message.get_snapshot().get_metadata();
                metadata.term <= message.term
                    && metadata.get_conf_state() == &self.node.store().state.conf_state
            }
            MessageType::MsgTimeoutNow => message.from == raft.leader_id,
            MessageType::MsgHeartbeatResponse
            | MessageType::MsgRequestVote
            | MessageType::MsgRequestVoteResponse
            | MessageType::MsgRequestPreVote
            | MessageType::MsgRequestPreVoteResponse => true,
            // Only the leader itself proposes, asks for a read index or hands over.
            MessageType::MsgPropose
            | MessageType::MsgReadIndex
            | MessageType::MsgReadIndexResp
            | MessageType::MsgTransferLeader
            | MessageType::MsgHup
            | MessageType::MsgBeat
            | MessageType::MsgUnreachable
            | MessageType::MsgSnapStatus
            | MessageType::MsgCheckQuorum => false,
        }
    }
}

/// Whether the entries follow each other from the one that the message names on, and hold nothing
/// but the caller's bytes.
fn has_sound_entries(message: &Message) -> bool {
    let mut previous = (message.index, message.log_term);
    message.entries.iter().all(|entry| {
        let (index, term) = previous;
        previous = (entry.index, entry.term);
        index.checked_add(1) == Some(entry.index)
            && (term..=message.term).contains(&entry.term)
            && entry.entry_type() == EntryType::EntryNormal
    })
}

#[cfg(test)]
mod tests {
    use raft::eraftpb::{ConfState, Entry, Snapshot, SnapshotMetadata};

    use super::*;
    use crate::replica::tests::{elected, exchange};

    fn message(kind: MessageType, from: u64, to: u64, term: u64) -> Message {
        let mut message = Message::default();
        message.set_msg_type(kind);
        (message.from, message.to, message.term) = (from, to, term);
        message
    }

    fn append(message: Message, entries: [(u64, u64); 2]) -> Message {
        let entries = entries.map(|(index, term)| Entry {
            index,
            term,
            ..Entry::default()
        });
        Message {
            index: 1,
            log_term: 1,
            entries: entries.to_vec(),
            ..message
        }
    }

    #[test]
    fn records_proposed_together_are_entries_of_their_own_in_one_message() {
        let dir = tempfile::tempdir().unwrap();
        let (mut nodes, mut disks) = elected(dir.path());
        let leader = nodes.get_mut(&1).unwrap();
        let records = [b"a", b"b", b"c"].map(|record| record.to_vec());
        let first = leader.propose_all(records.to_vec()).unwrap();
        let entries = leader.advance();
        assert!(entries.is_empty(), "none has a majority");
        let sent = leader.take_messages(true);
        assert_eq!(sent.len(), 2, "one for each peer");
        for message in &sent {
            let sent = message.entries.iter().map(|entry| entry.data.clone());
            assert!(sent.eq(records.clone()));
        }
        for message in sent {
            nodes
                .get_mut(&message.to)
                .unwrap()
                .receive(message)
                .unwrap();
        }
        exchange(&mut nodes, &mut disks);
        let index = |entry: &Entry| entry.index;
        for node in nodes.values() {
            let committed = node.committed_entries().unwrap();
            assert!(committed.iter().skip(1).map(index).eq(first..first + 3));
        }
    }

    #[test]
    fn no_message_of_a_broken_peer_does_harm() {
        let dir = tempfile::tempdir().unwrap();
        let (mut nodes, mut disks) = elected(dir.path());
        let term = nodes[&1].term();
        let far = u64::MAX;
        let to_follower = |kind| message(kind, 1, 2, term);
        let to_leader = |kind| message(kind, 2, 1, term);
        let mut conf_change = append(to_follower(MessageType::MsgAppend), [(2, 1), (3, 1)]);
        conf_change.entries[1].entry_type = EntryType::EntryConfChange.into();
        let metadata = SnapshotMetadata {
            conf_state: Some(ConfState::from((vec![2], Vec::new()))),
            index: 9,
            term,
        };
        let unsound = [
            Message {
                commit: far,
                ..to_follower(MessageType::MsgHeartbeat)
            },
            append(to_follower(MessageType::MsgAppend), [(2, 1), (4, 1)]),
            append(to_follower(MessageType::MsgAppend), [(2, 1), (3, 0)]),
            append(to_follower(MessageType::MsgAppend), [(2, 1), (3, far)]),
            conf_change,
            Message {
                snapshot: Some(Snapshot {
                    metadata: Some(metadata),
                    ..Snapshot::default()
                }),
                ..to_follower(MessageType::MsgSnapshot)
            },
            to_follower(MessageType::MsgPropose),
            message(MessageType::MsgTimeoutNow, 3, 2, term),
            to_follower(MessageType::MsgHup),
            Message {
                index: far,
                ..to_leader(MessageType::MsgAppendResponse)
            },
            append(to_leader(MessageType::MsgPropose), [(2, 1), (3, 1)]),
            to_leader(MessageType::MsgTransferLeader),
            message(MessageType::MsgHeartbeatResponse, 7, 1, term),
            message(MessageType::MsgAppendResponse, 1, 1, term),
        ];
        for message in unsound {
            let node = nodes.get_mut(&message.to).unwrap();
            assert!(!node.is_sound(&message), "{message:?}");
            node.receive(message).unwrap();
        }
        exchange(&mut nodes, &mut disks);
        nodes
            .get_mut(&1)
            .unwrap()
            .propose(b"entry".to_vec())
            .unwrap();
        exchange(&mut nodes, &mut disks);
        for node in nodes.values_mut() {
            node.tick();
        }
        exchange(&mut nodes, &mut disks);
        for node in nodes.values() {
            assert_eq!((node.term(), node.applied()), (term, 2));
        }
    }
}
