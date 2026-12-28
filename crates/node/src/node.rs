//! A machine's part of the cluster, driven by its caller.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::mem;
use std::path::Path;

use colossal_core::{Attempt, Evidence, GatewayId, Refusal, Rows, Seed, Time};
use colossal_log::Mark;
use colossal_store::{Memory, Store, Unused};
use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::{Rng as _, SeedableRng as _};

use crate::action::{Action, Answer, Job, JobId, Ran};
use crate::askers::{Askers, Who};
use crate::chore::{Chore, Done, Kind};
use crate::claimed::Claimed;
use crate::copies::Coming;
use crate::fitness::{Fitness, Fitnesses};
use crate::ids::{Asker, NodeId};
use crate::lead::{Lead, encode};
use crate::log::{Log, Opened};
use crate::message::{Message, Reply, Word};
use crate::newcomer::{Lives, Round, Standing, Waiting};
use crate::state::State;
use crate::submission::Submission;
use crate::{Error, Result};

mod chores;
mod cluster;
mod course;
mod joining;
#[cfg(test)]
mod tests;

/// How many ticks pass before a machine asks or says again what may have been lost on the way.
const REPEAT: u64 = 10;

/// The bytes of a record from outside. Nothing that the core accepts is larger, and what fits into no
/// message would stop the log for good.
const MOST_FROM_OUTSIDE: usize = 32 << 20;

/// What a node has to know at its start.
#[derive(Clone, Debug)]
pub struct Config {
    pub id: NodeId,
    /// All machines of the cluster, this one too.
    pub members: BTreeSet<NodeId>,
    pub memory: Memory,
    /// A checkpoint is taken when the log has grown by so many bytes, or after a minute.
    pub log: usize,
    /// How many bytes of the log are kept as history after it is trimmed. None for all.
    pub history: Option<u64>,
    /// From the system's randomness, and new at each start. Names of gateways and the seeds of
    /// agents' steps come from it.
    pub seed: [u8; 32],
}

/// One machine's log and state, and while it leads, everything under way.
///
/// It does nothing on its own. The caller tells it what happened, in any order, and then takes out
/// what there is to do: [`take_actions`](Self::take_actions), a batch for the journal whenever a
/// thread for it is free, and a job whenever a worker is.
pub struct Node {
    id: NodeId,
    members: BTreeSet<NodeId>,
    now: Time,
    /// Whether the time was told since the leader last did a part of what takes long.
    is_new_round: bool,
    ticks: u64,
    random: ChaCha20Rng,
    health: Health,
    pub(crate) standing: Standing,
    mark: Mark,
    lives: Lives,
    pub(crate) log: Log,
    pub(crate) state: State,
    /// Some while this machine leads.
    pub(crate) lead: Option<Lead>,
    /// The last round of the majority for reads, in any lead.
    reads: u64,
    /// The last copy that was sent, in any lead.
    copies: u64,
    askers: Askers,
    pub(crate) claimed: Claimed,
    fitnesses: Fitnesses,
    coming: Coming,
    actions: Vec<Action>,
}

impl fmt::Debug for Node {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Node")
            .field("id", &self.id)
            .field("term", &self.log.replica.term())
            .field("leader", &self.leader())
            .field("state", &self.state.store)
            .finish_non_exhaustive()
    }
}

/// After an error, what is in memory may not be what is on disk.
enum Health {
    Runs,
    /// The caller doesn't know yet.
    Failed(Error),
    Stopped,
}

impl Node {
    /// Opens the machine's log and state in this directory, which has to be there, or makes them
    /// there. No gateway of an earlier start may be able to send any more.
    pub fn open(directory: &Path, config: Config) -> Result<Self> {
        let memory = config.memory;
        Self::open_with(directory, config, |log| Store::open(directory, log, memory))
    }

    pub(crate) fn open_with(
        directory: &Path,
        config: Config,
        open_store: impl FnOnce(colossal_store::Log) -> colossal_store::Result<Store>,
    ) -> Result<Self> {
        let Config { id, members, .. } = config;
        if id == NodeId(0) || !members.contains(&id) {
            return Err(Error::NotMember(id));
        }
        let ids: Vec<_> = members.iter().map(|member| member.raft()).collect();
        let Opened {
            mut log,
            store,
            mut archive,
            is_new,
        } = Log::open(directory, id.raft(), &ids, open_store)?;
        if let Some(bytes) = config.history {
            archive.set_bound(bytes);
        }
        let mut random = ChaCha20Rng::from_seed(config.seed);
        let standing = if is_new {
            // Nobody has enough for its vote before the others have said how much that is.
            log.replica.only_follow(0, (u64::MAX, u64::MAX));
            Standing::Asking(Round::First, BTreeMap::new())
        } else {
            Standing::Whole
        };
        Ok(Self {
            id,
            members,
            now: Time(0),
            is_new_round: true,
            ticks: 0,
            health: Health::Runs,
            standing,
            mark: Mark::of(directory),
            lives: Lives::default(),
            log,
            state: State::new(store, archive, config.log),
            lead: None,
            reads: 0,
            copies: 0,
            askers: Askers::new(random.next_u64()),
            claimed: Claimed::new(id),
            fitnesses: Fitnesses::new(),
            coming: Coming::None,
            actions: Vec::new(),
            random,
        })
    }

    /// The time now. It may jump, but what a deadline or a pause means depends on it. Say it before
    /// each round of [`take_actions`](Self::take_actions): in each, a leader does only a part of what
    /// would keep everyone waiting.
    pub fn set_time(&mut self, now: Time) {
        self.now = now;
        self.is_new_round = true;
    }

    /// When to begin the next round even if nothing happens until then.
    pub fn next_wake(&self) -> Option<Time> {
        self.lead.as_ref()?.work.as_ref()?.next_wake()
    }

    /// Asks for this record to be accepted. The asker gets one [`Answer`].
    pub fn submit(&mut self, asker: Asker, submission: Submission) {
        self.run(|node| {
            if node.lead.is_some() {
                return node.take_submission(Who::Here(asker), submission);
            }
            let submission = Box::new(submission);
            node.ask(asker, |number| Word::Submit { number, submission });
            Ok(())
        });
    }

    /// Asks to read [`rows`](Self::rows) that hold everything accepted before now. The asker gets
    /// one [`Answer`].
    pub fn read(&mut self, asker: Asker) {
        self.run(|node| {
            match &mut node.lead {
                Some(lead) => lead.read(Who::Here(asker)),
                None => node.ask(asker, |number| Word::Read { number }),
            }
            Ok(())
        });
    }

    /// What came of a job. Say nothing of a job that was forgotten, or say it: it is ignored.
    pub fn ran(&mut self, job: JobId, ran: Ran) {
        self.run(|node| {
            if let Some(work) = node.lead.as_mut().and_then(|lead| lead.work.as_mut()) {
                work.ran(node.state.rows(), job, ran, node.ticks)?;
            }
            Ok(())
        });
    }

    /// Names a new gateway of this machine. It lives until [`gateway_ended`](Self::gateway_ended).
    pub fn name_gateway(&mut self) -> GatewayId {
        let gateway = self.id.gateway(self.random.next_u64());
        self.claimed.started(gateway);
        gateway
    }

    /// Chooses this gateway for the attempt that [`Action::Claim`] asked for.
    pub fn claim(&mut self, attempt: Attempt, gateway: GatewayId) {
        self.run(|node| {
            let Some(work) = node.lead.as_mut().and_then(|lead| lead.work.as_mut()) else {
                return Ok(());
            };
            if node.claimed.lives(gateway) {
                work.claim(node.state.rows(), attempt, gateway)?;
            } else {
                work.choose_again(node.state.rows(), attempt)?;
            }
            Ok(())
        });
    }

    /// What became of an attempt from [`Action::Call`]. [`Evidence::Lost`] may be said of a `once`
    /// call only if it can surely not go out any more.
    pub fn settled(&mut self, attempt: Attempt, evidence: Evidence) {
        self.run(|node| {
            if node.claimed.holds(attempt) {
                node.claimed.settled(attempt, evidence);
            } else if let Some(work) = node.lead.as_mut().and_then(|lead| lead.work.as_mut()) {
                work.settled(attempt, evidence);
            }
            Ok(())
        });
    }

    /// The gateway can surely send nothing any more, and all that it said was passed on. Its other
    /// `once` calls are lost, and nobody will ever know what became of them.
    pub fn gateway_ended(&mut self, gateway: GatewayId) {
        self.run(|node| {
            node.claimed.ended(gateway);
            node.ask_for_gateways();
            Ok(())
        });
    }

    /// Says whether this machine can do a leader's work. If it can't, another one leads, as long as
    /// there is one that can.
    pub fn set_fitness(&mut self, fitness: Fitness) {
        self.fitnesses.own = fitness;
    }

    /// How this machine is, or another. Only the leader hears that from the others, and one that is
    /// away seems fit to it.
    pub fn fitness(&self, id: NodeId) -> Option<Fitness> {
        if id == self.id {
            return Some(self.own_fitness());
        }
        self.lead.as_ref()?;
        self.fitnesses.of(id, self.ticks)
    }

    /// Everything there is to do by now, but for batches and jobs. An error stops the node for
    /// good. It has to be opened again.
    pub fn take_actions(&mut self) -> Result<Vec<Action>> {
        self.run(Self::advance);
        self.may_go_on()?;
        Ok(mem::take(&mut self.actions))
    }

    /// The next batch for the journal, if there is one that can be written beside those under way.
    /// Whatever comes until then goes into it, so take it only when a thread is free.
    pub fn take_batch(&mut self) -> Result<Option<Chore>> {
        self.may_go_on()?;
        Ok(self.log.take_batch().map(Chore))
    }

    /// Deletes so many bytes of the history that the log has left behind, or as much as there is, from
    /// the oldest on.
    pub fn shrink_history(&mut self, bytes: u64) {
        self.state.shrink_archive(bytes);
    }

    /// The room that rows left in the state's file.
    pub fn unused(&self) -> Unused {
        self.state.store.unused()
    }

    /// Whether calls and steps may begin. If not, only what is under way goes on, and whatever ends
    /// something.
    pub fn may_begin(&self) -> bool {
        self.fitnesses.own != Fitness::Leaving && self.have_room()
    }

    /// Whether nothing is lost if this machine ends now: no other machine waits for it to hand the
    /// lead over, and the log has all that its gateways and people did.
    pub fn may_end(&self) -> bool {
        let is_idle = |lead: &Lead| self.members.len() == 1 && lead.is_idle();
        self.claimed.is_empty() && self.lead.as_ref().is_none_or(is_idle)
    }

    fn have_room(&self) -> bool {
        self.fitnesses.have_room(self.members.len(), self.ticks)
    }

    /// The next job, from the agent that has waited longest. Take it only when a worker is free,
    /// since it holds everything that the step will see.
    pub fn take_job(&mut self) -> Result<Option<Job>> {
        let mut job = None;
        self.run(|node| {
            if node.may_begin()
                && let Some(work) = node.lead.as_mut().and_then(|lead| lead.work.as_mut())
            {
                let random = &mut node.random;
                let seed = || {
                    let mut seed = Seed([0; 32]);
                    random.fill_bytes(&mut seed.0);
                    seed
                };
                job = work.take_job(node.state.rows(), node.now, seed)?;
            }
            Ok(())
        });
        self.may_go_on()?;
        Ok(job)
    }

    /// The state as far as it is applied here.
    pub fn rows(&self) -> &dyn Rows {
        self.state.rows()
    }

    /// Who leads, as far as this machine knows.
    pub fn leader(&self) -> Option<NodeId> {
        self.log.replica.leader().and_then(NodeId::from_raft)
    }

    /// What keeps this machine from taking part in everything, if anything does.
    pub fn waits_for(&self) -> Option<Waiting> {
        self.standing.waits_for(self.others())
    }

    /// Does something unless the node has failed.
    fn run(&mut self, act: impl FnOnce(&mut Self) -> Result<()>) {
        if matches!(self.health, Health::Runs)
            && let Err(error) = act(self)
        {
            self.health = Health::Failed(error);
        }
    }

    fn may_go_on(&mut self) -> Result<()> {
        if matches!(self.health, Health::Runs) {
            return Ok(());
        }
        match mem::replace(&mut self.health, Health::Stopped) {
            Health::Failed(error) => Err(error),
            Health::Runs | Health::Stopped => Err(Error::Stopped),
        }
    }

    fn tell(&mut self, to: NodeId, word: Word) {
        let life = self.log.life;
        self.actions.push(Action::Tell(to, Message { life, word }));
    }

    fn answer(&mut self, asker: Asker, answer: Answer) {
        self.actions.push(Action::Answer(asker, answer));
    }

    fn act(&mut self, kind: Kind) {
        self.actions.push(Action::Do(Chore(kind)));
    }

    /// What came of a chore.
    pub fn did(&mut self, done: Done) {
        self.run(|node| node.take_outcome(done.0?));
    }

    /// Asks the leader, if there is one.
    fn ask(&mut self, asker: Asker, question: impl FnOnce(u64) -> Word) {
        if let Some(leader) = self.leader() {
            let number = self.askers.ask(asker, leader, self.ticks);
            self.tell(leader, question(number));
        } else {
            self.answer(asker, Answer::AskAgain);
        }
    }

    /// Answers whoever asked, here or on another machine.
    fn reply(&mut self, who: Who, reply: Reply) {
        let asker = match who {
            Who::Here(asker) => asker,
            Who::There(machine, number) => {
                return self.tell(machine, Word::Reply { number, reply });
            }
        };
        let answer = match reply {
            Reply::Done(number) => Answer::Done(number),
            Reply::Refused(refusal) => Answer::Refused(refusal),
            Reply::Busy => Answer::Busy,
            Reply::Full => Answer::Full,
            Reply::AskAgain => Answer::AskAgain,
            Reply::ReadAt(index) => return self.askers.read_at(index, asker),
        };
        self.answer(asker, answer);
    }

    /// Lets a submission in if this machine leads and has room for it.
    fn take_submission(&mut self, who: Who, submission: Submission) -> Result<()> {
        let has_room = self.state.has_room();
        let have_room = self.have_room();
        let reply = match &mut self.lead {
            None => Reply::AskAgain,
            // Whoever leads next takes it.
            Some(_) if self.fitnesses.own == Fitness::Leaving => Reply::AskAgain,
            Some(_) if submission.is_new_work() && !have_room => Reply::Full,
            Some(lead) if submission.is_new_work() && (lead.is_busy() || !has_room) => Reply::Busy,
            Some(lead) => {
                let record = encode(self.state.rows(), &submission.into_record(), self.now)?;
                if record.len() <= MOST_FROM_OUTSIDE {
                    lead.propose(record, Some(who));
                    return Ok(());
                }
                Reply::Refused(Refusal::TooLarge)
            }
        };
        self.reply(who, reply);
        Ok(())
    }
}
