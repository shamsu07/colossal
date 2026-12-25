//! What every replica does with committed records: apply them, hand what they wrote to the store,
//! and snapshot, restore and reset the state they build.
//!
//! Replicas agree only by applying the same records in the same order, so nothing here may let a
//! record's effect depend on anything else.

use std::collections::BTreeMap;
use std::mem;

use colossal_log::Filled;

use super::requests::{Requests, digest_of};
use super::{Checkpoint, Receipt, Release, Runtime, Usage};
use crate::agent::{Agent, AgentId, Event, Response, State, Step, envelope};
use crate::partition::{Channels, Letter, Mail};
use crate::record::{self, AgentRecord, Batch, Record, Settled};
use crate::{Error, Result};

impl Runtime {
    /// Applies newly committed entries, releases calls that have committed, writes what they
    /// wrote to the store, and snapshots the state when the log has grown.
    ///
    /// A deposed leader first discards what it ran ahead of the log, and starts again from its
    /// snapshot. So does a replica whose leader sent a snapshot in place of entries it lacked. A
    /// new leader releases pending calls without responses or reconciliation markers.
    #[expect(clippy::too_many_lines, reason = "step 3 replaces this")]
    pub(super) fn catch_up(&mut self) -> Result<()> {
        let mut committed = self.replica.advance();
        // A peer snapshot replaces the log. Never advance the store past a snapshot that
        // could still disappear on a crash. persisted() calls us again after the sync.
        if self.replica.restoring() {
            if self.serving {
                self.reset();
            }
            return Ok(());
        }
        let deposed = self.serving && !self.replica.can_serve();
        if deposed || self.replica.snapshot().0 > self.applied {
            self.reset();
            self.restore()?;
            committed = self.replica.committed_entries()?;
        }
        for entry in committed {
            if entry.index <= self.applied {
                continue;
            }
            for record in record::decode(&entry.data)? {
                self.apply_committed(record)?;
            }
            self.applied = entry.index;
        }
        if !self.serving && self.replica.can_serve() {
            self.serving = true;
            self.released
                .extend(self.agents.values().filter_map(Agent::releasable));
            self.mail.extend(self.channels.lead());
            let mut agents: Vec<_> = self.agents.keys().copied().collect();
            agents.sort_unstable();
            for id in agents {
                self.wake(id);
            }
        }
        let commit = self.replica.applied();
        let waiting = &mut self.waiting;
        let ready = if waiting.back().is_some_and(|(index, _)| *index <= commit) {
            waiting.len()
        } else {
            waiting
                .iter()
                .take_while(|(index, _)| *index <= commit)
                .count()
        };
        for (_, release) in waiting.drain(..ready) {
            match release {
                Release::Bytes(bytes) => self.usage.pending -= bytes,
                Release::Call(call) => self.released.push(call),
                Release::Receipt(token) => self.receipts.push(Receipt::Committed(token)),
                Release::Mail(mail) => {
                    match mail {
                        Mail::Ack { to, through, .. } => self.channels.acked(to, through),
                        Mail::Message { to, seq, .. } => self.channels.release(to, seq),
                        Mail::Blocked { .. } => {}
                    }
                    self.mail.push(mail);
                }
                Release::Store(id, writes) => {
                    let (entries, _) = self.unstored.get_mut(&id).expect("held until stored");
                    *entries -= 1;
                    if *entries == 0 {
                        self.unstored.remove(&id);
                    }
                    self.unwritten.push((id, writes));
                }
            }
        }
        self.flush()?;
        // A follower that installs a snapshot lacks what the entries it covers wrote. The store
        // may also hold what later entries wrote, which the follower then writes again.
        let store = self.store.as_deref_mut().ok_or(Error::Stopped)?;
        self.replica.fill_snapshots(|data| {
            let metadata = record::metadata_len(data)?;
            if metadata > record::MAX_SNAPSHOT {
                return Ok(Filled::TooLarge);
            }
            if self.streaming {
                data.truncate(metadata);
            } else if metadata == data.len()
                && !store.each(|id, state| record::append_snapshot_state(data, id, &state))?
            {
                return Ok(Filled::TooLarge);
            }
            Ok::<_, Error>(Filled::Whole)
        })?;
        self.compact()
    }

    pub(super) fn flush(&mut self) -> Result<()> {
        self.store
            .as_mut()
            .ok_or(Error::Stopped)?
            .write(self.replica.applied(), mem::take(&mut self.unwritten));
        Ok(())
    }

    /// Rebuilds the state from the snapshot the log starts from.
    fn restore(&mut self) -> Result<()> {
        let (index, snapshot) = self.replica.snapshot();
        for record in record::decode(snapshot)? {
            self.apply_committed(record)?;
        }
        self.applied = index;
        Ok(())
    }

    /// Snapshots the state once the log has outgrown its last snapshot, and takes a checkpoint, to
    /// trim the log behind it, once the replica has applied the entries it holds (see
    /// [`Replica::applied`]). The state is that of
    /// the entries through `applied` only while the leader has nothing unproposed, so a leader
    /// can snapshot what it has run ahead of the log and need not stop to let commits catch up.
    fn compact(&mut self) -> Result<()> {
        let ahead = self.applied > self.replica.snapshot().0;
        if ahead
            && self.unsaved.is_none()
            && self.archive.is_some()
            && self.batch.is_empty()
            && self.sealed.is_empty()
            && self.replica.wants_snapshot(self.compaction_floor)
        {
            self.unsaved = Some((self.applied, self.snapshot(), self.requests.recent()));
        }
        let applied = self.replica.applied();
        if let Some((index, snapshot, requests)) =
            self.unsaved.take_if(|(index, ..)| *index <= applied)
        {
            let store = self.store.as_mut().ok_or(Error::Stopped)?;
            self.checkpoint = Some(Checkpoint {
                start: self.replica.durable_start(),
                index,
                snapshot,
                requests,
                covered: self.replica.cover(index),
                store: store.checkpoint(index),
                archive: self.archive.take().expect("one checkpoint at a time"),
            });
        }
        Ok(())
    }

    /// The state as records that rebuild it, without the agents' state, which the store holds,
    /// and without what only a leader knows. The checkpoint adds the retry window, whose size would
    /// hold up commits here. An open invocation keeps its steps, so it replays as before.
    /// Agents go in order of id, so that a snapshot of the same state is the same bytes on every
    /// replica.
    fn snapshot(&self) -> Batch {
        // State changes little between snapshots, so the last one tells how much room to reserve.
        let last = self.replica.snapshot().1.len();
        let mut batch = Batch::with_capacity(last + last / 8);
        for (&id, &(tenant, revision)) in &self.bindings {
            batch.append_binding(id, tenant, revision);
        }
        let agents: BTreeMap<_, _> = self.agents.iter().collect();
        for (&id, agent) in agents {
            for (handle, target, tenant) in agent.capabilities() {
                batch.append_grant(id, handle, target, tenant);
            }
            for event in agent.inbox() {
                batch.append_event(id, event);
            }
            for step in agent.steps() {
                batch.append_step(id, step);
            }
            if let Some(response) = agent.response() {
                batch.append_response(id, response);
            } else if agent.uncertain() {
                batch.append_uncertain(id);
            }
        }
        let parked: BTreeMap<_, _> = self.parked.iter().collect();
        for (&id, records) in parked {
            for record in records {
                batch.append_agent(id, record);
            }
        }
        for channel in self.channels.snapshot() {
            batch.append_channel(&channel);
        }
        batch
    }

    pub(super) fn reset(&mut self) {
        for agent in self.agents.values_mut() {
            agent.reset();
        }
        self.parked.clear();
        self.bindings.clear();
        self.channels = Channels::new(self.partition);
        self.requests = Requests::default();
        self.applied = 0;
        self.serving = false;
        self.batch = Batch::default();
        self.usage = Usage::default();
        let held = self.unproposed.drain(..);
        let held = held.chain(self.sealed.drain(..).flat_map(|(_, releases)| releases));
        let held = held.chain(self.waiting.drain(..).map(|(_, release)| release));
        self.receipts
            .extend(held.filter_map(|release| match release {
                Release::Receipt(token) => Some(Receipt::Unknown(token)),
                Release::Call(_) | Release::Mail(_) | Release::Store(..) | Release::Bytes(_) => {
                    None
                }
            }));
        self.ready.clear();
        self.backlog.clear();
        self.released.clear();
        self.mail.clear();
        self.unsaved = None;
        self.unstored.clear();
    }

    fn apply_committed(&mut self, record: Record) -> Result<()> {
        if let Record::Binding(id, tenant, revision) = &record {
            let binding = (*tenant, *revision);
            if self
                .bindings
                .get(id)
                .is_some_and(|expected| *expected != binding)
                || self
                    .agents
                    .get(id)
                    .is_some_and(|agent| agent.binding() != binding)
            {
                return Err(Error::Revision(*id));
            }
        }
        self.apply(record);
        Ok(())
    }

    #[expect(clippy::too_many_lines, reason = "step 3 replaces this")]
    pub(super) fn apply(&mut self, record: Record) {
        match record {
            Record::Binding(id, tenant, revision) => {
                self.bindings.insert(id, (tenant, revision));
            }
            Record::Agent(id, AgentRecord::State(state)) => self.unwritten.push((id, state)),
            Record::Agent(id, record) => self.apply_to(id, record),
            Record::Sent {
                sender,
                tenant,
                handle,
                to,
                to_tenant,
                message,
            } => {
                let letter = Letter::Sent {
                    sender,
                    handle,
                    message,
                };
                self.channels.send(tenant, to, to_tenant, letter);
            }
            Record::Received {
                from,
                seq,
                agent,
                event,
            } => {
                self.channels.take(from, seq);
                self.apply_to(agent, AgentRecord::Event(event));
            }
            Record::Refused {
                from,
                seq,
                sender,
                handle,
                message,
            } => {
                self.channels.take(from, seq);
                self.channels.bounce(sender, handle, message);
            }
            Record::Acked { to, through, rooms } => {
                self.channels.acknowledge(to, through, &rooms);
            }
            Record::Input {
                request,
                agent,
                event,
            } => {
                // The state machine takes each id once, as in the Raft dissertation (6.3). The
                // leader checks first only to keep duplicates out of the log and refuse reuse.
                if self.requests.take(request, digest_of(agent, &event), None) {
                    self.apply_to(agent, AgentRecord::Event(Event::Message(event)));
                }
            }
            Record::Request {
                request,
                digest,
                handle,
            } => {
                self.requests.take(request, digest, handle);
            }
            Record::Channel(record) => self.channels.restore(record),
        }
    }

    pub(super) fn apply_to(&mut self, id: AgentId, record: AgentRecord) {
        if let Some(agent) = self.agents.get_mut(&id) {
            let backlog = self.backlog.entry(agent.tenant()).or_default();
            let writes = apply(agent, record, backlog, &mut self.usage);
            if !writes.is_empty() {
                self.unwritten.push((id, writes));
            }
        } else {
            self.usage.queued += parked_bytes(&record);
            if matches!(record, AgentRecord::Grant { .. }) {
                self.usage.grants += 1;
            }
            self.parked.entry(id).or_default().push(record);
        }
    }
}

/// A parked record is charged an empty envelope beside what it holds.
pub(super) fn parked_bytes(record: &AgentRecord) -> usize {
    match record {
        AgentRecord::Event(event) => event.envelope(),
        AgentRecord::Response(response) | AgentRecord::Settled(Settled { response, .. }) => {
            envelope(&[]) + response.len()
        }
        AgentRecord::Ran(ran) | AgentRecord::Rejected(ran) => envelope(&[]) + ran.footprint(),
        AgentRecord::Step(step) => envelope(&[]) + step.footprint(),
        AgentRecord::Grant { .. } | AgentRecord::Uncertain | AgentRecord::State(_) => envelope(&[]),
    }
}

/// Applies `record` to `agent`, counting what it queues or ends in `backlog`, its tenant's, and in
/// `usage`. Returns what it writes to the agent's state.
pub(super) fn apply(
    agent: &mut Agent,
    record: AgentRecord,
    backlog: &mut usize,
    usage: &mut Usage,
) -> State {
    let restore = |agent: &Agent, ran| {
        agent
            .restore(ran)
            .expect("every replica has the invocation as the leader had it")
    };
    match record {
        AgentRecord::Event(event) => {
            *backlog += event.footprint();
            usage.queued += event.envelope();
            agent.queue(event);
        }
        AgentRecord::Ran(ran) => {
            let step = restore(agent, ran);
            return settle(agent, step, backlog, usage);
        }
        AgentRecord::Rejected(ran) => {
            let step = restore(agent, ran).refuse();
            return settle(agent, step, backlog, usage);
        }
        AgentRecord::Step(step) => return settle(agent, step, backlog, usage),
        AgentRecord::Response(response) | AgentRecord::Settled(Settled { response, .. }) => {
            usage.results += response.len();
            agent.respond(response);
        }
        AgentRecord::Uncertain => agent.mark_uncertain(),
        AgentRecord::Grant {
            handle,
            target,
            tenant,
        } => {
            usage.grants += 1;
            agent.grant(handle, target, tenant);
        }
        AgentRecord::State(state) => return state,
    }
    State::new()
}

/// Returns what the step wrote, which is nothing unless it ended an invocation.
pub(super) fn settle(
    agent: &mut Agent,
    step: Step,
    backlog: &mut usize,
    usage: &mut Usage,
) -> State {
    usage.results -= agent.response().map_or(0, Response::len);
    usage.histories -= agent.history_bytes();
    let ended = agent.settle(step);
    usage.histories += agent.history_bytes();
    let Some((event, writes)) = ended else {
        return State::new();
    };
    usage.queued -= event.envelope();
    *backlog = backlog
        .checked_sub(event.footprint())
        .expect("an event was counted when it was queued");
    writes
}
