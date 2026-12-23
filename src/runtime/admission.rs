//! What the serving leader takes in: events, mail, grants and the results of calls, each refused if
//! it would not fit the partition's budgets.
//!
//! The leader changes its state before the entry commits, so every change here must also append the
//! record from which a follower reaches the same state.

use std::collections::btree_map::Entry;
use std::{io, mem};

use sha2::{Digest, Sha256};

use super::requests::digest_of;
use super::{
    MAX_BACKLOG, MAX_GRANTS, MAX_QUEUE, MAX_RESULT, MAX_RESULTS, Receipt, Release, Runtime,
};
use crate::agent::{
    Agent, AgentId, Call, CallId, Event, Handle, Response, TenantId, envelope, footprint,
};
use crate::partition::{Admission, Letter, Mail, Partition};
use crate::record::{AgentRecord, Record, RequestId};
use crate::{Error, Result};

impl Runtime {
    /// Queues `event` for agent `id`, which may be added later. Fails with [`Error::Busy`] if the
    /// agent's tenant has 16 MiB of input waiting on this partition or its aggregate budget
    /// is full. Results have a separate allowance so they can clear a full input queue.
    pub fn send(&mut self, id: AgentId, event: &[u8]) -> Result<()> {
        self.check_serving()?;
        if !self.partition.holds(id) {
            return Err(Error::WrongPartition);
        }
        self.admit(id, event)?;
        self.queue(id, Event::Message(event.to_vec()));
        Ok(())
    }

    /// Queues `event` for agent `id` unless an input with the same `request` was taken recently,
    /// so a client can send it again until it hears that it committed. The partition remembers its
    /// last 100,000 keyed inputs and grants. Reusing `request` for another event fails with
    /// [`Error::RequestReused`], and new input fails as [`Runtime::send`] does.
    pub fn send_once(&mut self, request: RequestId, id: AgentId, event: &[u8]) -> Result<()> {
        self.check_serving()?;
        if !self.partition.holds(id) {
            return Err(Error::WrongPartition);
        }
        match self.requests.get(request) {
            Some(taken) if taken.digest != digest_of(id, event) => {
                Err(Error::RequestReused(request))
            }
            Some(_) => Ok(()),
            None => {
                self.admit(id, event)?;
                self.bind(id);
                self.batch.append_input(request, id, event);
                self.wake(id);
                self.apply(Record::Input {
                    request,
                    agent: id,
                    event: event.to_vec(),
                });
                Ok(())
            }
        }
    }

    /// Lets agent `holder` message agent `target`, an agent of `tenant`, through the returned
    /// handle. Either agent may be added later. Tell the holder its handle, for example in an
    /// event.
    pub fn grant(&mut self, holder: AgentId, target: AgentId, tenant: TenantId) -> Result<Handle> {
        self.check_serving()?;
        if !self.partition.holds(holder) {
            return Err(Error::WrongPartition);
        }
        if self.usage.grants >= MAX_GRANTS
            || (!self.agents.contains_key(&holder) && self.queued() + envelope(&[]) > MAX_QUEUE)
        {
            return Err(Error::Busy);
        }
        self.reserve_entry()?;
        let mut bytes = [0; 8];
        getrandom::fill(&mut bytes).map_err(io::Error::other)?;
        let handle = Handle(u64::from_le_bytes(bytes));
        self.bind(holder);
        self.batch.append_grant(holder, handle, target, tenant);
        let grant = AgentRecord::Grant {
            handle,
            target,
            tenant,
        };
        self.apply(Record::Agent(holder, grant));
        Ok(handle)
    }

    /// Like [`Runtime::grant`], but remembers the handle within the input retry window.
    pub fn grant_once(
        &mut self,
        request: RequestId,
        holder: AgentId,
        target: AgentId,
        tenant: TenantId,
    ) -> Result<Handle> {
        self.check_serving()?;
        if !self.partition.holds(holder) {
            return Err(Error::WrongPartition);
        }
        if !self.agents.contains_key(&holder) {
            return Err(Error::NoAgent(holder));
        }
        let digest = Sha256::new()
            .chain_update(b"grant")
            .chain_update(holder.0.to_le_bytes())
            .chain_update(target.0.to_le_bytes())
            .chain_update(tenant.0.to_le_bytes())
            .finalize()
            .into();
        if let Some(taken) = self.requests.get(request) {
            return taken
                .handle
                .filter(|_| taken.digest == digest)
                .ok_or(Error::RequestReused(request));
        }
        let handle = self.grant(holder, target, tenant)?;
        self.batch.append_request(request, digest, Some(handle));
        self.requests.take(request, digest, Some(handle));
        Ok(handle)
    }

    /// Takes mail from another partition. A message becomes an event for its agent, unless it was
    /// taken before or came ahead of one still missing, and is acknowledged once that commits. A
    /// message for an agent whose tenant has too much waiting is refused instead, and goes back to
    /// its sender as a bounce. Bounces are never refused.
    ///
    /// An acknowledgement says how much room the agent's tenant has left, and the sender holds
    /// further messages for that tenant's agents until there is room for them, so that they
    /// wait instead of bouncing. A sender that holds messages asks for the room every
    /// [`Runtime::resend`].
    pub fn deliver(&mut self, mail: Mail) -> Result<()> {
        self.check_serving()?;
        if mail.to() != self.partition {
            return Err(Error::WrongPartition);
        }
        self.reserve_entry()?;
        match mail {
            Mail::Message {
                from,
                seq,
                agent,
                letter,
                ..
            } => {
                if !self.partition.holds(agent) {
                    return Err(Error::WrongPartition);
                }
                match self.channels.admit(from, seq) {
                    Admission::Take => {
                        let size = envelope(letter.message());
                        if size > MAX_BACKLOG || self.queued() + size > MAX_QUEUE {
                            // No acknowledgement until the event or its bounce fits.
                            return Err(Error::Busy);
                        }
                        self.take(from, seq, agent, letter);
                        let ack = self.ack(from, seq, agent);
                        self.unproposed.push(Release::Mail(ack));
                    }
                    Admission::Taken {
                        acked: Some(through),
                    } => {
                        let ack = self.ack(from, through, agent);
                        self.mail.push(ack);
                    }
                    Admission::Taken { acked: None } | Admission::Early => {}
                }
            }
            Mail::Ack {
                from,
                through,
                rooms,
                ..
            } => {
                if rooms.len() <= MAX_GRANTS && self.channels.is_new_ack(from, through, &rooms) {
                    self.batch.append_acked(from, through, &rooms);
                    let sent = self.channels.acknowledge(from, through, &rooms);
                    self.unproposed.extend(sent.into_iter().map(Release::Mail));
                }
            }
            Mail::Blocked { from, tenants, .. } => {
                if tenants.len() > MAX_GRANTS {
                    return Err(Error::Busy);
                }
                let rooms = tenants
                    .into_iter()
                    .map(|tenant| (tenant, self.room(tenant)));
                self.mail.push(Mail::Ack {
                    from: self.partition,
                    to: from,
                    through: self.channels.acknowledged(from),
                    rooms: rooms.collect(),
                });
            }
        }
        Ok(())
    }

    /// Takes the `seq`th message from `from`, for `agent`: as an event, or as a bounce for its
    /// sender if `agent`'s tenant has too much waiting.
    fn take(&mut self, from: Partition, seq: u64, agent: AgentId, letter: Letter) {
        let event = match letter {
            Letter::Sent {
                sender,
                handle,
                message,
            } if !self.has_room(agent, &message) => {
                self.batch
                    .append_refused(from, seq, sender, handle, &message);
                self.channels.take(from, seq);
                let mail = self.channels.bounce(sender, handle, message);
                self.unproposed.push(Release::Mail(mail));
                return;
            }
            Letter::Sent { message, .. } => Event::Message(message),
            Letter::Bounced { handle, message } => Event::Bounced { handle, message },
        };
        self.bind(agent);
        self.batch.append_received(from, seq, agent, &event);
        self.wake(agent);
        self.apply(Record::Received {
            from,
            seq,
            agent,
            event,
        });
    }

    /// An acknowledgement to `from` through `through`, with the room left for `agent`'s tenant.
    fn ack(&self, from: Partition, through: u64, agent: AgentId) -> Mail {
        let tenant = self.agents.get(&agent).map(Agent::tenant);
        Mail::Ack {
            from: self.partition,
            to: from,
            through,
            rooms: tenant
                .map(|tenant| (tenant, self.room(tenant)))
                .into_iter()
                .collect(),
        }
    }

    /// Mail for the caller to carry to other partitions. Each message leaves once it commits here,
    /// and again whenever a new leader of this partition starts to serve, until it is acknowledged.
    pub fn take_mail(&mut self) -> Vec<Mail> {
        if self.stopped {
            return Vec::new();
        }
        mem::take(&mut self.mail)
    }

    /// On the serving leader, sends every unacknowledged message again, for any lost on the way,
    /// and asks for room wherever messages are held.
    pub fn resend(&mut self) {
        if self.is_serving() {
            self.mail.extend(self.channels.unacked());
            self.mail.extend(self.channels.blocked());
        }
    }

    /// Stages the result of `call` for the next proposal, independently of its continuation.
    /// A late duplicate fails with [`Error::NotWaiting`]. On [`Error::Busy`], retry the
    /// same result after proposing and running ready continuations.
    pub fn resume(&mut self, call: &Call, result: &[u8]) -> Result<()> {
        if result.len() > MAX_RESULT {
            return Err(Error::Refused("oversized result".into()));
        }
        // A late answer never needs space. Do not keep retrying it under pressure.
        self.check_waiting(call)?;
        if result.len() > MAX_RESULTS.saturating_sub(self.usage.results) {
            return Err(Error::Busy);
        }
        self.respond(call.agent, Response::Answer(result.to_vec()));
        Ok(())
    }

    /// Like [`Runtime::resume`] for a `call` that brought no result. The agent is told `reason`,
    /// of at most 1 KiB, and decides what to do. Say in it whether the call may have taken effect.
    pub fn fail(&mut self, call: &Call, reason: &str) -> Result<()> {
        // Small enough to need no room, so that a failure never has to wait for any.
        if reason.len() > 1 << 10 {
            return Err(Error::Refused("oversized reason".into()));
        }
        self.check_waiting(call)?;
        self.respond(call.agent, Response::Failed(reason.to_owned()));
        Ok(())
    }

    fn check_waiting(&self, call: &Call) -> Result<()> {
        self.check_serving()?;
        let agent = self
            .agents
            .get(&call.agent)
            .ok_or(Error::NoAgent(call.agent))?;
        if agent.tenant() != call.tenant {
            return Err(Error::Refused("invalid call tenant".into()));
        }
        agent.check_waiting(call.id)
    }

    fn respond(&mut self, id: AgentId, response: Response) {
        self.split_entry();
        self.batch.append_response(id, &response);
        self.wake(id);
        self.apply_to(id, AgentRecord::Response(response));
    }

    /// Reserve one attempt for a trusted host whose provider cannot deduplicate.
    /// Use a fresh receipt token. Propose the claim and submit the call only after
    /// [`Receipt::Committed`] for that token. Never submit on [`Receipt::Unknown`].
    /// A committed claim survives failover as an uncertain call until a verified
    /// result arrives, even if the host crashed before sending anything.
    pub fn claim_call(&mut self, call: &Call, token: u64) -> Result<()> {
        self.check_serving()?;
        if self.agents.get(&call.agent).is_some_and(Agent::uncertain) {
            return Err(Error::NotWaiting {
                agent: call.agent,
                call: call.id,
            });
        }
        self.mark_uncertain(call)?;
        self.receipt(token);
        Ok(())
    }

    /// Pauses reissue of a call whose outcome is unknown. Propose the change before relying
    /// on it. A crash before commitment still requires downstream idempotency.
    pub fn mark_uncertain(&mut self, call: &Call) -> Result<()> {
        self.check_serving()?;
        self.split_entry();
        let agent = self
            .agents
            .get_mut(&call.agent)
            .ok_or(Error::NoAgent(call.agent))?;
        if agent.pending_call().as_ref() != Some(call) {
            return Err(Error::NotWaiting {
                agent: call.agent,
                call: call.id,
            });
        }
        if !agent.uncertain() {
            self.batch.append_uncertain(call.agent);
            agent.mark_uncertain();
        }
        Ok(())
    }

    /// On the leader, inspect the call awaiting reconciliation. After checking the provider
    /// by call ID, pass its confirmed result to [`Runtime::resume`], or what went wrong to
    /// [`Runtime::fail`], and propose it.
    pub fn uncertain_call(&self, id: AgentId) -> Result<Option<Call>> {
        self.check_serving()?;
        let agent = self.agents.get(&id).ok_or(Error::NoAgent(id))?;
        Ok(if agent.uncertain() {
            agent.pending_call()
        } else {
            None
        })
    }

    /// On the leader, the call that agent `id` waits on.
    pub(crate) fn open_call(&self, id: AgentId) -> Result<Option<CallId>> {
        self.check_serving()?;
        let agent = self.agents.get(&id).ok_or(Error::NoAgent(id))?;
        Ok(agent.open_call())
    }

    pub(crate) fn releasable(&self, id: AgentId) -> Option<Call> {
        self.check_serving().ok()?;
        self.agents.get(&id)?.releasable()
    }

    /// Asks for `token` back from [`Runtime::take_receipts`] once the input this node has taken so
    /// far has committed, so the caller can tell its clients.
    pub fn receipt(&mut self, token: u64) {
        if !self.is_serving() {
            self.receipts.push(Receipt::Unknown(token));
        } else if !self.batch.is_empty() {
            self.unproposed.push(Release::Receipt(token));
        } else if let Some((_, releases)) = self.sealed.last_mut() {
            releases.push(Release::Receipt(token));
        } else {
            self.waiting
                .push_back((self.applied, Release::Receipt(token)));
        }
    }

    pub fn take_receipts(&mut self) -> Vec<Receipt> {
        mem::take(&mut self.receipts)
    }

    fn check_serving(&self) -> Result<()> {
        if self.stopped {
            return Err(Error::Stopped);
        }
        if !self.serving {
            return Err(Error::NotServing);
        }
        Ok(())
    }

    fn admit(&mut self, id: AgentId, event: &[u8]) -> Result<()> {
        if !self.has_room(id, event) || self.queued() + envelope(event) > MAX_QUEUE - MAX_BACKLOG {
            return Err(Error::Busy);
        }
        self.reserve_entry()
    }

    /// Whether agent `id`'s tenant can have more waiting. An agent not added yet has no tenant to
    /// count against.
    pub(super) fn has_room(&self, id: AgentId, message: &[u8]) -> bool {
        let room = self
            .agents
            .get(&id)
            .map_or(MAX_BACKLOG as u64, |agent| self.room(agent.tenant()));
        footprint(message) as u64 <= room
    }

    /// What more `tenant` can have waiting here: in its agents' queues, and sent by them and held
    /// for credit.
    fn room(&self, tenant: TenantId) -> u64 {
        let queued = self.backlog.get(&tenant).copied().unwrap_or(0);
        let waiting = queued + self.channels.held(tenant);
        MAX_BACKLOG.saturating_sub(waiting) as u64
    }

    /// Queues `event` for agent `id`, of this partition.
    pub(super) fn queue(&mut self, id: AgentId, event: Event) {
        self.bind(id);
        self.batch.append_event(id, &event);
        self.wake(id);
        self.apply_to(id, AgentRecord::Event(event));
    }

    /// Bind a known agent before its first durable input. A parked input has no owner yet.
    pub(super) fn bind(&mut self, id: AgentId) {
        if let Some(agent) = self.agents.get(&id)
            && let Entry::Vacant(entry) = self.bindings.entry(id)
        {
            let (tenant, revision) = agent.binding();
            entry.insert((tenant, revision));
            self.batch.append_binding(id, tenant, revision);
        }
    }
}
