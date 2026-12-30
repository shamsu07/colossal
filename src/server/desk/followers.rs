//! Those who wait for a reply or watch an agent, and who hears what models say meanwhile.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::{Duration, Instant};

use colossal_core::{AgentRef, CallName, Caller, Digest, EffectId, Name, RequestId};
use colossal_door::{Held, Live, RequestName, Signature, Speech};

/// The kernel says when a request is settled, but not of those that were settled while this machine
/// was behind. So each is looked at now and then, and whether its caller may still know.
const REQUEST: Duration = Duration::from_secs(5);
/// Nobody says when an agent changes.
const AGENT: Duration = Duration::from_secs(1);
/// The pieces of one call that wait until it is known who hears them.
const PIECES: usize = 64;
/// The calls of one agent that are remembered.
const CALLS: usize = 64;
/// Those who watch one agent at once. Each of them gets each piece.
const WATCHERS: usize = 100;
/// The followers among whom one read looks for an audience.
const PART: usize = 100;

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
    /// Hears all turns. With the digest of what was last said of the agent.
    Agent(AgentRef, Digest),
}

/// A part of the body of a good answer, as a gateway got it.
#[derive(Debug)]
pub(crate) struct Piece {
    pub(crate) piece: colossal_gateway::Piece,
    /// The room that it takes until it is told or dropped.
    pub(crate) _held: Held,
}

/// What to tell them all.
pub(crate) struct Told {
    pub(crate) hearers: Vec<AskId>,
    pub(crate) live: Live,
}

/// Who hears a call, and how to read it.
#[derive(Clone, Debug)]
pub(crate) struct Audience {
    pub(crate) tool: Name,
    pub(crate) speech: Speech,
    pub(crate) hearers: Vec<AskId>,
}

/// A search for the audience of a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Search {
    pub(crate) call: CallName,
    /// Tells it from an earlier one, which knew fewer followers.
    number: u64,
}

enum Call {
    Asking(Asking),
    Known(Audience),
}

struct Asking {
    number: u64,
    /// The parts of the followers that are still looked through.
    left: usize,
    found: Option<Audience>,
    /// What came meanwhile.
    pieces: Vec<Piece>,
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
    searches: u64,
}

impl Subject {
    pub(crate) fn agent(&self) -> Option<AgentRef> {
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
    /// Whether it can be [added](Self::add). Whoever waits for a reply always can, since the message was
    /// taken in.
    pub(crate) fn has_room_for(&self, follower: &Follower) -> bool {
        let Subject::Agent(agent, _) = follower.subject else {
            return true;
        };
        let watches = |id: &&AskId| {
            let subject = self.all.get(id).map(|(follower, _)| &follower.subject);
            matches!(subject, Some(Subject::Agent(..)))
        };
        let followers = self.by_agent.get(&agent).map(|agent| &agent.followers);
        followers.into_iter().flatten().filter(watches).count() < WATCHERS
    }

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

    /// Searches keep their numbers, since what the last ones found may still come.
    pub(crate) fn clear(&mut self) {
        let searches = self.searches;
        *self = Self {
            searches,
            ..Self::default()
        };
    }

    pub(crate) fn has(&self, id: AskId) -> bool {
        self.all.contains_key(&id)
    }

    /// Notes what was last said of an agent.
    pub(crate) fn saw(&mut self, id: AskId, digest: Digest) {
        if let Some((follower, _)) = self.all.get_mut(&id)
            && let Subject::Agent(_, last) = &mut follower.subject
        {
            *last = digest;
        }
    }

    pub(crate) fn has_agents(&self) -> bool {
        !self.by_agent.is_empty()
    }

    /// The agents that somebody follows.
    pub(crate) fn agents(&self) -> Vec<AgentRef> {
        self.by_agent.keys().copied().collect()
    }

    pub(crate) fn next_due(&self) -> Option<Instant> {
        self.due.first().map(|(due, _)| *due)
    }

    /// Those who are due. Each is due again a while after [`Self::was_looked_at`].
    pub(crate) fn take_due(&mut self, now: Instant) -> Vec<(AskId, Follower)> {
        let mut taken = Vec::new();
        while let Some((due, id)) = self.due.first().copied()
            && due <= now
        {
            self.due.pop_first();
            let follower = self.all.get(&id);
            taken.extend(follower.map(|(follower, _)| (id, follower.clone())));
        }
        taken
    }

    pub(crate) fn was_looked_at(&mut self, id: AskId, now: Instant) {
        if let Some((follower, due)) = self.all.get_mut(&id) {
            self.due.remove(&(*due, id));
            *due = now + follower.subject.pause();
            self.due.insert((*due, id));
        }
    }

    /// Those who wait for this request.
    pub(crate) fn waiting_for(&self, caller: Caller, request: RequestId) -> Vec<(AskId, Follower)> {
        let ids = self.by_request.get(&(caller, request));
        let ids = ids.into_iter().flatten();
        ids.filter_map(|id| Some((*id, self.all.get(id)?.0.clone())))
            .collect()
    }

    /// Whom to tell of a piece. Gives those to look for an audience among, in parts, if nobody did
    /// yet.
    pub(crate) fn hear(&mut self, piece: Piece) -> Heard {
        let call = piece.piece.attempt.call;
        let Some(agent) = self.by_agent.get_mut(&call.agent) else {
            return Heard::Nothing;
        };
        match agent.calls.get_mut(&call.effect) {
            Some(Call::Known(audience)) => Heard::Tell(tell(audience, piece)),
            Some(Call::Asking(asking)) => {
                if asking.pieces.len() < PIECES {
                    asking.pieces.push(piece);
                }
                Heard::Nothing
            }
            None => {
                self.searches += 1;
                let number = self.searches;
                let asking = Asking {
                    number,
                    left: agent.followers.len().div_ceil(PART),
                    found: None,
                    pieces: vec![piece],
                };
                agent.calls.insert(call.effect, Call::Asking(asking));
                if agent.calls.len() > CALLS {
                    agent.calls.pop_first();
                }
                let all = &self.all;
                let parts = agent.followers.chunks(PART).map(|ids| {
                    let known = |id: &AskId| Some((*id, all.get(id)?.0.clone()));
                    ids.iter().filter_map(known).collect()
                });
                Heard::Ask(Search { call, number }, parts.collect())
            }
        }
    }

    /// Notes the audience in one part of the followers. After the last part it gives what to tell them
    /// of the pieces that came meanwhile. If nobody could say who hears the call, those are lost, and
    /// the next one asks again.
    pub(crate) fn found(
        &mut self,
        Search { call, number }: Search,
        audience: Option<Audience>,
    ) -> Vec<Told> {
        let Some(agent) = self.by_agent.get_mut(&call.agent) else {
            return Vec::new();
        };
        let asking = match agent.calls.get_mut(&call.effect) {
            Some(Call::Asking(asking)) if asking.number == number => asking,
            Some(Call::Asking(_) | Call::Known(_)) | None => return Vec::new(),
        };
        let Some(mut audience) = audience else {
            agent.calls.remove(&call.effect);
            return Vec::new();
        };
        if let Some(others) = asking.found.take() {
            audience.hearers.extend(others.hearers);
        }
        asking.left -= 1;
        if asking.left > 0 {
            asking.found = Some(audience);
            return Vec::new();
        }
        let pieces = std::mem::take(&mut asking.pieces).into_iter();
        let told = pieces.map(|piece| tell(&audience, piece)).collect();
        agent.calls.insert(call.effect, Call::Known(audience));
        told
    }
}

pub(crate) enum Heard {
    /// Nobody listens, or it waits.
    Nothing,
    Tell(Told),
    Ask(Search, Vec<Vec<(AskId, Follower)>>),
}

fn tell(audience: &Audience, piece: Piece) -> Told {
    let colossal_gateway::Piece { attempt, at, bytes } = piece.piece;
    let live = Live::Piece {
        attempt,
        tool: audience.tool.clone(),
        speech: audience.speech,
        at,
        bytes,
    };
    Told {
        hearers: audience.hearers.clone(),
        live,
    }
}

#[cfg(test)]
mod tests {
    use colossal_core::{AgentId, Attempt, RecordNumber, StepNumber, Time, TurnNumber};
    use colossal_door::Room;

    use super::*;

    const AGENT: AgentRef = AgentRef {
        id: AgentId(1),
        birth: RecordNumber(1),
    };

    fn id(number: u64) -> AskId {
        AskId { door: 1, number }
    }

    fn follower() -> Follower {
        Follower {
            signature: Signature {
                caller: Caller::FIRST,
                hash: Digest([0; 32]),
            },
            subject: Subject::Agent(AGENT, Digest([0; 32])),
        }
    }

    fn with(count: usize) -> Followers {
        let mut followers = Followers::default();
        for number in 0..count {
            followers.add(id(number as u64), follower(), Instant::now());
        }
        followers
    }

    fn piece() -> Piece {
        let effect = EffectId {
            turn: TurnNumber(1),
            step: StepNumber(1),
            place: 0,
        };
        let call = CallName {
            agent: AGENT,
            effect,
        };
        Piece {
            piece: colossal_gateway::Piece {
                attempt: Attempt { call, number: 1 },
                at: 0,
                bytes: b"a".to_vec(),
            },
            _held: Room::new(1).take(1).unwrap(),
        }
    }

    fn search(followers: &mut Followers) -> (Search, Vec<Vec<(AskId, Follower)>>) {
        match followers.hear(piece()) {
            Heard::Ask(search, parts) => (search, parts),
            Heard::Nothing | Heard::Tell(_) => panic!("nobody has looked for them yet"),
        }
    }

    fn all_of(part: &[(AskId, Follower)]) -> Audience {
        Audience {
            tool: "tool".into(),
            speech: Speech::Other,
            hearers: part.iter().map(|(id, _)| *id).collect(),
        }
    }

    #[test]
    fn many_followers_are_looked_through_in_parts_and_hear_all_that_came_meanwhile() {
        let mut followers = with(2 * PART + 1);
        let (search, parts) = search(&mut followers);
        assert_eq!(
            parts.iter().map(Vec::len).collect::<Vec<_>>(),
            [100, 100, 1]
        );
        assert!(matches!(followers.hear(piece()), Heard::Nothing));
        for part in &parts[..2] {
            assert!(followers.found(search, Some(all_of(part))).is_empty());
        }
        let told = followers.found(search, Some(all_of(&parts[2])));
        let hearers: Vec<_> = told.iter().map(|told| told.hearers.len()).collect();
        assert_eq!(hearers, [2 * PART + 1; 2]);
        let Heard::Tell(told) = followers.hear(piece()) else {
            panic!("the audience is known");
        };
        assert_eq!(told.hearers.len(), 2 * PART + 1);
    }

    #[test]
    fn an_agent_has_only_so_many_who_watch() {
        let mut followers = with(WATCHERS - 1);
        let waits = Subject::Live(RequestName::new(Time(5), 7), AGENT);
        let waits = Follower {
            subject: waits,
            ..follower()
        };
        for number in 0..WATCHERS {
            assert!(followers.has_room_for(&waits));
            followers.add(id(1_000 + number as u64), waits.clone(), Instant::now());
        }
        assert!(followers.has_room_for(&follower()));
        followers.add(id(500), follower(), Instant::now());
        assert!(!followers.has_room_for(&follower()) && followers.has_room_for(&waits));
        followers.remove(id(0));
        assert!(followers.has_room_for(&follower()));
    }

    #[test]
    fn whoever_comes_during_a_search_is_not_left_out() {
        let mut followers = with(1);
        let (old, parts) = search(&mut followers);
        followers.add(id(1), follower(), Instant::now());
        let (new, both) = search(&mut followers);
        assert!(followers.found(old, Some(all_of(&parts[0]))).is_empty());
        let told = followers.found(new, Some(all_of(&both[0])));
        assert_eq!(told[0].hearers.len(), 2);
    }

    #[test]
    fn a_search_that_found_nothing_out_is_made_again() {
        let mut followers = with(1);
        let (first, _) = search(&mut followers);
        assert!(followers.found(first, None).is_empty());
        assert_ne!(search(&mut followers).0, first);
    }

    #[test]
    fn nobody_is_due_again_before_they_were_looked_at() {
        let mut followers = with(2);
        let now = Instant::now();
        assert_eq!(followers.take_due(now).len(), 2);
        let later = now + 10 * REQUEST;
        assert!(followers.take_due(later).is_empty());
        followers.was_looked_at(id(1), later);
        assert!(followers.take_due(later).is_empty());
        let due = followers.take_due(later + super::AGENT);
        assert_eq!(due.iter().map(|(id, _)| *id).collect::<Vec<_>>(), [id(1)]);
    }
}
