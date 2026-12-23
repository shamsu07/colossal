//! Several batches at the writer at once.

use super::*;

/// Lets another batch start at once, if it may.
fn skip_stagger(node: &mut Node) -> bool {
    node.next_sync = Instant::now();
    node.can_sync()
}

#[test]
fn a_batch_acknowledges_nothing_until_the_ones_before_it_are_durable() {
    let dir = tempfile::tempdir().unwrap();
    let (mut node, mut server) = alone(dir.path());
    let (release, resume) = channel();
    let resume = Mutex::new(Some(resume));
    let (start, started) = channel();
    Writer::run(
        |batch| {
            let first = resume.lock().unwrap().take();
            start.send(()).unwrap();
            if let Some(resume) = first {
                resume.recv_timeout(LIMIT).unwrap();
            }
            writer::persist(batch)
        },
        |writer| {
            node.receive(1, send(1))?;
            let before = Instant::now();
            node.start_sync(writer, &mut server)?;
            assert!(node.next_sync >= before + writer::STAGGER);
            node.next_sync = before + 2 * LIMIT;
            assert!(!node.can_sync());
            started.recv_timeout(LIMIT).unwrap();
            assert!(skip_stagger(&mut node));
            node.receive(2, send(2))?;
            node.start_sync(writer, &mut server)?;
            assert_eq!(node.syncing, 0..2);

            let timeout = Timespec::try_from(LIMIT).unwrap();
            let second = &mut writer.poll_fds(1)[..1];
            assert_eq!(event::poll(second, Some(&timeout)), Ok(1));
            node.complete_sync(writer)?;
            assert!(node.take_replies().is_empty());
            release.send(()).unwrap();
            finish(&mut node, writer)?;
            assert_eq!(node.take_replies(), [(1, Reply::Done), (2, Reply::Done)]);
            Ok(())
        },
    )
    .unwrap();
}

#[test]
fn a_stalled_disk_gets_no_more_batches_and_starts_no_election() {
    let dir = tempfile::tempdir().unwrap();
    let (mut node, cluster) = follower(dir.path());
    let mut server = Server::bind(2, &cluster.nodes, None).unwrap();
    let id = AgentId(1);
    stalled(|writer, release| {
        for index in 1..=writer::SYNCS {
            assert!(skip_stagger(&mut node));
            node.runtime(id).receive(append(index as u64, Vec::new()))?;
            node.start_sync(writer, &mut server)?;
            release.send(()).unwrap();
        }
        assert!(!skip_stagger(&mut node));
        let next = append(writer::SYNCS as u64 + 1, Vec::new());
        node.runtime(id).receive(next)?;
        for _ in 0..50 {
            node.tick()?;
        }
        assert_eq!(node.runtime(id).leader(), Some(1));
        finish(&mut node, writer)?;
        Ok(())
    });
}

#[test]
fn a_batch_that_needs_more_file_waits_for_the_ones_in_flight() {
    let dir = tempfile::tempdir().unwrap();
    let (mut node, mut server) = alone(dir.path());
    stalled(|writer, release| {
        for _ in 0..5 {
            work(&mut node);
        }
        node.start_sync(writer, &mut server)?;
        assert!(!node.journal.as_ref().unwrap().has_room());
        assert!(!skip_stagger(&mut node));
        release.send(()).unwrap();
        finish(&mut node, writer)?;
        node.receive(1, send(1))?;
        node.start_sync(writer, &mut server)?;
        assert!(node.journal.is_none());
        assert!(!skip_stagger(&mut node));
        release.send(()).unwrap();
        finish(&mut node, writer)?;
        assert!(node.journal.as_ref().unwrap().has_room());
        assert_eq!(node.take_replies(), [(1, Reply::Done)]);
        Ok(())
    });
}

/// Otherwise a crash could keep the new store and lose, with an earlier batch, the record of it.
#[test]
fn a_new_store_waits_for_the_batches_in_flight() {
    let dir = tempfile::tempdir().unwrap();
    let (mut node, cluster) = follower(dir.path());
    let mut server = Server::bind(2, &cluster.nodes, None).unwrap();
    let id = AgentId(1);
    stalled(|writer, release| {
        node.runtime(id).receive(append(1, vec![1]))?;
        node.start_sync(writer, &mut server)?;
        let mut stage = node.runtime(id).store().unwrap().stage()?;
        stage.insert(id, "key", "new")?;
        node.runtime(id).receive_staged(install(31), stage)?;
        assert!(skip_stagger(&mut node));
        node.start_sync(writer, &mut server)?;
        prepare(&mut node, writer)?;
        node.runtime(id).receive(append(32, Vec::new()))?;
        assert_eq!(node.syncing, 0..1);
        assert!(!skip_stagger(&mut node));

        release.send(()).unwrap();
        finish(&mut node, writer)?;
        assert!(node.runtime(id).store().is_none());
        node.start_sync(writer, &mut server)?;
        release.send(()).unwrap();
        finish(&mut node, writer)?;
        assert_eq!(node.runtime(id).store().unwrap().state(id)?["key"], "new");
        assert!(
            node.runtime(id).queued_for_disk(),
            "the append after the snapshot"
        );
        Ok(())
    });
    drop(node);
    Node::open(dir.path(), 2, cluster).unwrap();
}
