//! Agents' steps on the serving leader: handed out as jobs, journaled when their answers come back,
//! and proposed with the input taken meanwhile, in bounded entries.
//!
//! The leader applies a step before its entry commits, so what the step releases (calls, mail and
//! writes for the store) must wait in `unproposed` for the commit.

use std::collections::HashMap;
use std::mem;

use super::apply::settle;
use super::{
    MAX_BACKLOG, MAX_HISTORIES, MAX_JOB_BYTES, MAX_JOBS, MAX_PENDING, MAX_QUEUE, Release, Runtime,
    SPLIT_AT,
};
use crate::agent::{
    AgentId, Answer, Call, Event, Handle, Job, Response, State, Status, TenantId, envelope,
};
use crate::partition::Letter;
use crate::store::Store;
use crate::worker::{Room, Workers};
use crate::{Error, Result};

impl Runtime {
    /// Starts a bounded wave of ready steps for the caller to run and bring back to
    /// [`Runtime::finish`]. Only the serving leader runs agents.
    pub fn take_jobs(&mut self) -> Result<Vec<Job>> {
        self.take_within(&mut Room::unlimited())
    }

    /// Load only jobs that workers have room to accept.
    pub(crate) fn take_within(&mut self, room: &mut Room) -> Result<Vec<Job>> {
        if self.stopped {
            return Err(Error::Stopped);
        }
        // A failed state read can strand jobs already removed from the ready set.
        self.stopped = true;
        let mut jobs = Vec::new();
        while let Some(job) = self.start_job(room)? {
            jobs.push(job);
        }
        self.stopped = false;
        Ok(jobs)
    }

    fn start_job(&mut self, room: &mut Room) -> Result<Option<Job>> {
        while self.serving
            && let Some(store) = self.store.as_deref()
            && self.usage.jobs < MAX_JOBS
            && self.usage.job_bytes <= MAX_JOB_BYTES - (64 << 20)
            && !self.is_full()
            && let Some(id) = self.ready.pop(|tenant| room.fits(tenant))
        {
            if let Some(agent) = self.agents.get_mut(&id) {
                let unstored = &self.unstored;
                if let Some(job) = agent.start(|| read_state(store, unstored, id))? {
                    self.usage.job_bytes += agent.job_bytes();
                    self.usage.jobs += 1;
                    self.bind(id);
                    room.take(job.tenant);
                    return Ok(Some(job));
                }
            }
        }
        Ok(None)
    }

    /// Notes that `id`, if this node has it, may have a step to start.
    pub(super) fn wake(&mut self, id: AgentId) {
        if let Some(agent) = self.agents.get(&id) {
            self.ready.insert(agent.tenant(), id);
        }
    }

    /// Journals the step `answer` is for, to be proposed with the next entry. An answer to a job
    /// this node no longer waits on, such as one it handed out before it lost the lead, is dropped.
    pub fn finish(&mut self, answer: Answer) {
        if self.is_serving() {
            self.journal_step(answer);
        }
    }

    fn journal_step(&mut self, answer: Answer) {
        let id = answer.agent;
        let queued = self.queued();
        self.split_entry();
        let Some(agent) = self.agents.get_mut(&id) else {
            return;
        };
        let bytes = agent.job_bytes();
        let Some(step) = agent.finish(answer) else {
            return;
        };
        self.usage.job_bytes -= bytes;
        self.usage.jobs -= 1;
        self.usage.results -= step.response.as_ref().map_or(0, Response::len);
        let messages: usize = step.messages().map(|(_, message)| envelope(message)).sum();
        let waits = step.status == Status::Waiting;
        let freed = if waits {
            0
        } else {
            agent.inbox().next().map_or(0, Event::envelope)
        };
        let rejected = (waits
            && (!agent.fits_history(&step)
                || self.usage.histories + step.footprint() > MAX_HISTORIES))
            || (messages > 0 && queued - freed + messages > MAX_QUEUE - MAX_BACKLOG);
        let ran = agent.shorten(&step);
        let step = if rejected {
            // The worker outcome still belongs to replay. Never publish an effect or
            // commit writes from a step the partition lacked room to keep.
            self.batch.append_rejected(id, &ran);
            step.refuse()
        } else {
            self.batch.append_ran(id, &ran);
            step
        };
        let sender = (id, agent.tenant());
        let sent: Vec<_> = step
            .messages()
            .map(|(handle, message)| {
                let target = agent.target(handle).expect("checked before it was taken");
                (handle, target, message.to_vec())
            })
            .collect();
        let backlog = self.backlog.entry(agent.tenant()).or_default();
        let writes = settle(agent, step, backlog, &mut self.usage);
        self.unproposed
            .extend(agent.releasable().map(Release::Call));
        self.wake(id);
        if !writes.is_empty() {
            let (entries, held) = self.unstored.entry(id).or_default();
            *entries += 1;
            held.extend(writes.clone());
            self.unproposed.push(Release::Store(id, writes));
        }
        for (handle, to, message) in sent {
            self.route(sender, handle, to, message);
        }
    }

    /// Sends `message`, which `sender` sent through its `handle`, to `to`, both an agent and its
    /// tenant. In this partition it is queued if `to`'s tenant has room, and bounces back if not.
    /// In another, whose leader decides, it is mailed, or held until that leader says there is
    /// room for it, unless `sender`'s tenant has no room to hold it either, when it bounces.
    fn route(
        &mut self,
        (sender, tenant): (AgentId, TenantId),
        handle: Handle,
        (to, to_tenant): (AgentId, TenantId),
        message: Vec<u8>,
    ) {
        let here = self.partition.holds(to);
        if here && self.has_room(to, &message) {
            self.queue(to, Event::Message(message));
        } else if here
            || (self.channels.must_wait(to, to_tenant) && !self.has_room(sender, &message))
        {
            self.queue(sender, Event::Bounced { handle, message });
        } else {
            self.batch
                .append_sent((sender, tenant), handle, (to, to_tenant), &message);
            let letter = Letter::Sent {
                sender,
                handle,
                message,
            };
            if let Some(mail) = self.channels.send(tenant, to, to_tenant, letter) {
                self.unproposed.push(Release::Mail(mail));
            }
        }
    }

    /// Runs steps in `workers`, one at a time, until no agent has one to start or the pending
    /// byte budget fills, then proposes them. A node runs steps beside its loop instead.
    ///
    /// A worker that doesn't start leaves its step out for good, so the runtime stops.
    pub fn run(&mut self, workers: &mut Workers) -> Result<Vec<Call>> {
        self.change(|runtime| {
            while let Some(job) = runtime.start_job(&mut Room::unlimited())? {
                runtime.journal_step(workers.run(job)?);
            }
            runtime.propose_batch()
        })?;
        Ok(mem::take(&mut self.released))
    }

    /// Proposes what this node has taken and journaled since it last did, in bounded entries, and
    /// returns the calls that have committed since.
    pub fn propose(&mut self) -> Result<Vec<Call>> {
        self.change(Self::propose_batch)?;
        Ok(mem::take(&mut self.released))
    }

    fn propose_batch(&mut self) -> Result<()> {
        // change() holds the fail-stop guard throughout this internal operation.
        if !self.serving {
            return Err(Error::NotServing);
        }
        // What was taken waits. If the lead moves, it is discarded, as for any deposed leader.
        if self.replica.is_handing_over() {
            return self.catch_up();
        }
        if !self.batch.is_empty() {
            self.seal();
        }
        for (entry, releases) in self.sealed.drain(..) {
            let bytes = entry.len();
            let index = self.replica.propose(entry)?;
            debug_assert!(index > self.applied);
            self.applied = index;
            self.waiting.push_back((index, Release::Bytes(bytes)));
            self.waiting
                .extend(releases.into_iter().map(|release| (index, release)));
        }
        self.catch_up()
    }

    pub(super) fn reserve_entry(&mut self) -> Result<()> {
        if self.is_full() {
            return Err(Error::Busy);
        }
        self.split_entry();
        Ok(())
    }

    fn is_full(&self) -> bool {
        self.usage.pending + self.batch.len() >= MAX_PENDING || self.is_behind()
    }

    /// Never split a single operation or a step from the mail it emits. If only a
    /// prefix commits, the next leader can recover each committed operation in full.
    pub(super) fn split_entry(&mut self) {
        if self.batch.len() >= SPLIT_AT {
            self.seal();
        }
    }

    fn seal(&mut self) {
        self.usage.pending += self.batch.len();
        self.sealed.push((
            mem::take(&mut self.batch).into_bytes(),
            mem::take(&mut self.unproposed),
        ));
    }
}

/// What agent `id`'s finished invocations wrote: the store's, with what the leader holds back from
/// it laid over.
fn read_state(
    store: &Store,
    unstored: &HashMap<AgentId, (usize, State)>,
    id: AgentId,
) -> Result<State> {
    let mut state = store.state(id)?;
    if let Some((_, held)) = unstored.get(&id) {
        state.extend(held.clone());
    }
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::super::{MAX_RESULTS, Receipt};
    use super::*;
    use crate::agent::{Event, Output, Template};
    use crate::partition::Partition;
    use crate::record::{Batch, RequestId};

    #[test]
    fn job_waves_overlay_only_their_own_agents_pending_writes() {
        let dir = tempfile::tempdir().unwrap();
        let mut runtime =
            Runtime::open(&dir.path().join("journal"), Partition::ALL, 1, &[1]).unwrap();
        runtime.campaign().unwrap();
        let ids = [AgentId(1), AgentId(2)];
        for id in ids {
            runtime.add(id, TenantId(1), &Template::new(b"")).unwrap();
            runtime.send(id, b"first").unwrap();
        }
        let put = |value| Output::Put {
            key: "k".into(),
            value,
        };
        for job in runtime.take_jobs().unwrap() {
            let value = job.agent.to_string();
            runtime.finish(job.answer(Status::Done, vec![put(value)]));
        }
        runtime.propose().unwrap();
        runtime.send(ids[0], b"second").unwrap();
        let job = runtime.take_jobs().unwrap().pop().unwrap();
        runtime.finish(job.answer(Status::Done, vec![put("pending".into())]));
        assert_eq!(runtime.state(ids[0]).unwrap()["k"], "1");
        for id in ids {
            runtime.send(id, b"next").unwrap();
        }
        let jobs = runtime.take_jobs().unwrap();
        assert_eq!(jobs.len(), 2);
        for job in jobs {
            assert_eq!(
                job.state["k"],
                if job.agent == ids[0] { "pending" } else { "2" }
            );
        }
        runtime.propose().unwrap();
        assert_eq!(runtime.state(ids[0]).unwrap()["k"], "pending");
    }

    #[test]
    fn a_tenants_busy_agents_leave_the_next_job_to_another_tenant() {
        let dir = tempfile::tempdir().unwrap();
        let mut runtime =
            Runtime::open(&dir.path().join("journal"), Partition::ALL, 1, &[1]).unwrap();
        runtime.campaign().unwrap();
        for (id, tenant) in [(1, 1), (2, 1), (3, 1), (4, 2)] {
            let id = AgentId(id);
            let template = Template::new(b"");
            runtime.add(id, TenantId(tenant), &template).unwrap();
            runtime.send(id, b"go").unwrap();
        }
        let jobs = runtime.take_within(&mut Room::new(1, 0)).unwrap();
        let tenants: Vec<_> = jobs.iter().map(|job| job.tenant.0).collect();
        assert_eq!(tenants, [1, 2]);
    }

    #[test]
    fn a_log_that_a_checkpoint_holds_up_takes_no_more_work() {
        let dir = tempfile::tempdir().unwrap();
        let mut runtime =
            Runtime::open(&dir.path().join("journal"), Partition::ALL, 1, &[1]).unwrap();
        runtime.campaign().unwrap();
        let id = AgentId(1);
        runtime.add(id, TenantId(1), &Template::new(b"")).unwrap();
        runtime.propose().unwrap();

        let archive = runtime.archive.take();
        let event = vec![0; 8 << 20];
        runtime.send(id, &event).unwrap();
        while runtime.replica.log_bytes() < MAX_PENDING {
            let job = runtime.take_jobs().unwrap().pop().unwrap();
            runtime.finish(job.answer(Status::Done, vec![]));
            runtime.send(id, &event).unwrap();
            runtime.propose().unwrap();
        }
        assert!(matches!(runtime.send(id, b"more"), Err(Error::Busy)));
        assert!(runtime.take_jobs().unwrap().is_empty());

        runtime.archive = archive;
        runtime.propose().unwrap();
        assert_eq!(runtime.take_jobs().unwrap().len(), 1);
        runtime.send(id, b"more").unwrap();
    }

    #[test]
    fn a_follower_drops_appends_while_a_checkpoint_holds_up_its_log() {
        use raft::eraftpb::{Entry, Message, MessageType};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut runtime = Runtime::open(&path, Partition::ALL, 2, &[1, 2, 3]).unwrap();
        let append = |index: u64| {
            let mut batch = Batch::default();
            batch.append_event(AgentId(1), &Event::Message(vec![0; 16 << 20]));
            let mut message = Message {
                from: 1,
                to: 2,
                term: 1,
                index: index - 1,
                log_term: u64::from(index > 1),
                entries: vec![Entry {
                    index,
                    term: 1,
                    data: batch.into_bytes(),
                    ..Entry::default()
                }],
                ..Message::default()
            };
            message.set_msg_type(MessageType::MsgAppend);
            message
        };
        let archive = runtime.archive.take();
        for index in 1..=4 {
            runtime.receive(append(index)).unwrap();
        }
        assert_eq!(runtime.take_messages().len(), 4);
        runtime.receive(append(5)).unwrap();
        assert!(runtime.take_messages().is_empty());
        runtime.archive = archive;
        runtime.receive(append(5)).unwrap();
        assert_eq!(runtime.take_messages()[0].index, 5);
    }

    #[test]
    fn full_results_leave_the_call_pending_until_the_same_result_fits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut runtime = Runtime::open(&path, Partition::ALL, 1, &[1]).unwrap();
        runtime.campaign().unwrap();
        let id = AgentId(1);
        runtime.add(id, TenantId(1), &Template::new(b"")).unwrap();
        runtime.send(id, b"first").unwrap();
        let job = runtime.take_jobs().unwrap().pop().unwrap();
        runtime.finish(job.answer(Status::Waiting, vec![Output::Call(vec![])]));
        let call = runtime.propose().unwrap().pop().unwrap();
        runtime.usage.results = MAX_RESULTS;
        let mut stale = call.clone();
        stale.id.0 ^= 1;
        assert!(matches!(
            runtime.resume(&stale, b"late"),
            Err(Error::NotWaiting { .. })
        ));
        assert!(matches!(runtime.resume(&call, b"ok"), Err(Error::Busy)));
        assert_eq!(runtime.releasable(id).as_ref(), Some(&call));
        assert!(runtime.batch.is_empty());
        runtime.usage.results = 0;
        runtime.resume(&call, b"ok").unwrap();
        assert_eq!(runtime.usage.results, 2);
        let job = runtime.take_jobs().unwrap().pop().unwrap();
        assert_eq!(job.response, Some(Response::Answer(b"ok".to_vec())));
        runtime.finish(job.answer(Status::Done, vec![]));
        assert_eq!(runtime.usage.results, 0);
        assert_eq!(runtime.usage.histories, 0);
        assert_eq!(runtime.usage.job_bytes, 0);
        assert_eq!(runtime.queued(), 0);
    }

    #[test]
    fn sealed_entries_commit_separately_and_return_their_receipts_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut runtime = Runtime::open(&path, Partition::ALL, 1, &[1]).unwrap();
        runtime.campaign().unwrap();
        let before = runtime.applied;
        runtime.send(AgentId(1), b"first").unwrap();
        runtime.receipt(1);
        runtime.seal();
        runtime.receipt(2);
        runtime.send(AgentId(1), b"second").unwrap();
        runtime.receipt(3);
        runtime.propose().unwrap();
        assert_eq!(runtime.applied, before + 2);
        assert_eq!(runtime.usage.pending, 0);
        assert_eq!(runtime.take_receipts(), [1, 2, 3].map(Receipt::Committed));
        runtime.send(AgentId(1), b"third").unwrap();
        runtime.receipt(4);
        runtime.seal();
        runtime.reset();
        assert_eq!(runtime.take_receipts(), [Receipt::Unknown(4)]);
    }

    #[test]
    fn a_partial_commit_releases_receipts_and_retries_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let open = |id: u64| {
            let path = dir.path().join(id.to_string());
            Runtime::open(&path, Partition::ALL, id, &[1, 2]).unwrap()
        };
        let (mut leader, mut follower) = (open(1), open(2));
        leader.campaign().unwrap();
        while !leader.is_serving() {
            let messages = leader.take_messages();
            assert!(!messages.is_empty());
            for message in messages {
                follower.receive(message).unwrap();
            }
            for reply in follower.take_messages() {
                leader.receive(reply).unwrap();
            }
        }

        leader.send_once(RequestId(1), AgentId(1), b"one").unwrap();
        leader.receipt(1);
        leader.propose().unwrap();
        leader.send_once(RequestId(1), AgentId(1), b"one").unwrap();
        leader.receipt(2);
        for message in leader.take_messages() {
            follower.receive(message).unwrap();
        }

        // A retry of the first request after another proposal waits for both.
        leader.send(AgentId(1), b"two").unwrap();
        leader.receipt(3);
        leader.propose().unwrap();
        leader.send_once(RequestId(1), AgentId(1), b"one").unwrap();
        leader.receipt(4);
        assert!(leader.take_receipts().is_empty());
        for reply in follower.take_messages() {
            leader.receive(reply).unwrap();
        }
        assert_eq!(leader.take_receipts(), [1, 2].map(Receipt::Committed));
        leader.reset();
        assert_eq!(leader.take_receipts(), [3, 4].map(Receipt::Unknown));
    }
}
