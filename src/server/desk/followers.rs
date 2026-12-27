//! Those who wait for a reply or watch an agent, and who hears what models say meanwhile.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::{Duration, Instant};

use colossal_core::{AgentRef, CallName, Caller, EffectId, Name, RequestId};
use colossal_door::{Held, Json, Live, RequestName, Signature, Speech};

/// The kernel says when a request is settled, but not of those that were settled while this machine
/// was behind. So each is looked at now and then, and whether its caller may still know.
const REQUEST: Duration = Duration::from_secs(5);
/// Nobody says when an agent changes.
const AGENT: Duration = Duration::from_secs(1);
/// The pieces of one call that wait until it is known who hears them.
const PIECES: usize = 64;
/// The calls of one agent that are remembered.
const CALLS: usize = 64;

/// An ask of one door. The door that takes its place counts from 1 again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct AskId {
    pub(crate) door: u64,
    pub(crate) number: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct Follower {
    pub(crate) signature: Signature,
    pub(crate) subject: Subject,
}

#[derive(Clone, Debug)]
pub(crate) enum Subject {
    Reply(RequestName),
    /// Also hears the turn of this agent that takes the message in.
    Live(RequestName, AgentRef),
    /// Hears all turns. With what was last said of the agent.
    Agent(AgentRef, Json),
}

/// A part of the body of a good answer, as a gateway got it.
#[derive(Debug)]
pub(crate) struct Piece {
    pub(crate) piece: colossal_gateway::Piece,
    /// The room that it takes until it is told or dropped.
    pub(crate) _held: Held,
}

/// Who hears a call, and how to read it.
#[derive(Clone, Debug)]
pub(crate) struct Audience {
    pub(crate) tool: Name,
    pub(crate) speech: Speech,
    pub(crate) hearers: Vec<AskId>,
}

enum Call {
    /// Someone looks for its audience.
    Asking(Vec<Piece>),
    Known(Audience),
}

#[derive(Default)]
struct Agent {
    followers: Vec<AskId>,
    calls: BTreeMap<EffectId, Call>,
}

#[derive(Default)]
pub(crate) struct Followers {
    all: BTreeMap<AskId, (Follower, Instant)>,
    due: BTreeSet<(Instant, AskId)>,
    by_request: HashMap<(Caller, RequestId), Vec<AskId>>,
    by_agent: HashMap<AgentRef, Agent>,
}

impl Subject {
    fn agent(&self) -> Option<AgentRef> {
        match self {
            Self::Reply(_) => None,
            Self::Live(_, agent) | Self::Agent(agent, _) => Some(*agent),
        }
    }

    fn request(&self) -> Option<RequestId> {
        match self {
            Self::Reply(name) | Self::Live(name, _) => Some(name.id()),
            Self::Agent(..) => None,
        }
    }

    fn pause(&self) -> Duration {
        match self {
            Self::Reply(_) | Self::Live(..) => REQUEST,
            Self::Agent(..) => AGENT,
        }
    }
}

impl Followers {
    pub(crate) fn add(&mut self, id: AskId, follower: Follower, now: Instant) {
        if let Some(request) = follower.subject.request() {
            let key = (follower.signature.caller, request);
            self.by_request.entry(key).or_default().push(id);
        }
        if let Some(agent) = follower.subject.agent() {
            let agent = self.by_agent.entry(agent).or_default();
            agent.followers.push(id);
            // They have a new audience.
            agent.calls.clear();
        }
        self.due.insert((now, id));
        self.all.insert(id, (follower, now));
    }

    pub(crate) fn remove(&mut self, id: AskId) {
        let Some((follower, due)) = self.all.remove(&id) else {
            return;
        };
        self.due.remove(&(due, id));
        if let Some(request) = follower.subject.request() {
            let key = (follower.signature.caller, request);
            if let Some(others) = self.by_request.get_mut(&key) {
                others.retain(|other| *other != id);
                if others.is_empty() {
                    self.by_request.remove(&key);
                }
            }
        }
        if let Some(reference) = follower.subject.agent()
            && let Some(agent) = self.by_agent.get_mut(&reference)
        {
            agent.followers.retain(|other| *other != id);
            if agent.followers.is_empty() {
                self.by_agent.remove(&reference);
            }
        }
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn has(&self, id: AskId) -> bool {
        self.all.contains_key(&id)
    }

    /// Notes what was last said of an agent.
    pub(crate) fn saw(&mut self, id: AskId, json: Json) {
        if let Some((follower, _)) = self.all.get_mut(&id)
            && let Subject::Agent(_, last) = &mut follower.subject
        {
            *last = json;
        }
    }

    pub(crate) fn next_due(&self) -> Option<Instant> {
        self.due.first().map(|(due, _)| *due)
    }

    /// So many of those who are due. They are due again after a while.
    pub(crate) fn take_due(&mut self, now: Instant, most: usize) -> Vec<(AskId, Follower)> {
        let mut taken = Vec::new();
        while let Some((due, id)) = self.due.first().copied()
            && due <= now
            && taken.len() < most
        {
            self.due.pop_first();
            if let Some((follower, due)) = self.all.get_mut(&id) {
                *due = now + follower.subject.pause();
                self.due.insert((*due, id));
                taken.push((id, follower.clone()));
            }
        }
        taken
    }

    /// Those who wait for this request.
    pub(crate) fn waiting_for(&self, caller: Caller, request: RequestId) -> Vec<(AskId, Follower)> {
        let ids = self.by_request.get(&(caller, request));
        let ids = ids.into_iter().flatten();
        ids.filter_map(|id| Some((*id, self.all.get(id)?.0.clone())))
            .collect()
    }

    /// Whom to tell of a piece. Gives those to look for an audience among, if nobody did yet.
    pub(crate) fn hear(&mut self, piece: Piece) -> Heard {
        let call = piece.piece.attempt.call;
        let Some(agent) = self.by_agent.get_mut(&call.agent) else {
            return Heard::Nothing;
        };
        match agent.calls.get_mut(&call.effect) {
            Some(Call::Known(audience)) => Heard::Tell(tell(audience, piece)),
            Some(Call::Asking(pieces)) => {
                if pieces.len() < PIECES {
                    pieces.push(piece);
                }
                Heard::Nothing
            }
            None => {
                agent.calls.insert(call.effect, Call::Asking(vec![piece]));
                if agent.calls.len() > CALLS {
                    agent.calls.pop_first();
                }
                let followers = agent.followers.iter();
                let followers = followers.filter_map(|id| Some((*id, self.all.get(id)?.0.clone())));
                Heard::Ask(followers.collect())
            }
        }
    }

    /// Gives what to tell them of the pieces that came meanwhile. If nobody could say who hears the
    /// call, those are lost, and the next one asks again.
    pub(crate) fn found(
        &mut self,
        call: CallName,
        audience: Option<Audience>,
    ) -> Vec<(AskId, Live)> {
        let Some(agent) = self.by_agent.get_mut(&call.agent) else {
            return Vec::new();
        };
        let Some(audience) = audience else {
            agent.calls.remove(&call.effect);
            return Vec::new();
        };
        let Some(known) = agent.calls.get_mut(&call.effect) else {
            return Vec::new();
        };
        let told = match known {
            Call::Known(_) => Vec::new(),
            Call::Asking(pieces) => {
                let pieces = std::mem::take(pieces).into_iter();
                pieces.flat_map(|piece| tell(&audience, piece)).collect()
            }
        };
        *known = Call::Known(audience);
        told
    }
}

pub(crate) enum Heard {
    /// Nobody listens, or it waits.
    Nothing,
    Tell(Vec<(AskId, Live)>),
    Ask(Vec<(AskId, Follower)>),
}

fn tell(audience: &Audience, piece: Piece) -> Vec<(AskId, Live)> {
    let colossal_gateway::Piece { attempt, at, bytes } = piece.piece;
    let live = Live::Piece {
        attempt,
        tool: audience.tool.clone(),
        speech: audience.speech,
        at,
        bytes,
    };
    let hearers = audience.hearers.iter();
    hearers.map(|id| (*id, live.clone())).collect()
}
