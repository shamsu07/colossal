//! The loop of a desk: every ask from its first reading of the rows to its last answer.

use std::sync::mpsc::Receiver;
use std::time::Instant;

use colossal_core::{AgentRef, BoundaryId, Build, Caller, Command, Name, Refusal, Rows};
use colossal_door::{
    Answer, Ask, Code, Follow, Heard, How, Json, Live, Problem, RequestName, Signature, What, view,
};
use colossal_node::Submission;
use colossal_steps::Fault;

use super::super::handle::{Age, Handle};
use super::super::{live, now};
use super::changes::{self, Then, Wanted};
use super::doorway::{Doorway, Setup};
use super::followers::{AskId, Follower, Followers, Heard as Hearing, Piece, Subject, Told};
use super::looks::{self, Look};
use super::readers::Readers;
use super::visitor::{self, Result, Visitor};
use super::{Accepted, Found, News, Post, Reaction, dry, questions};

pub(crate) struct Keeper {
    post: Post,
    handle: Handle,
    doorway: Doorway,
    followers: Followers,
    readers: Readers,
    /// When other machines hear again whom people here follow.
    next_word: Instant,
}

impl Keeper {
    pub(crate) fn new(post: Post, handle: Handle, setup: Setup) -> Self {
        Self {
            doorway: Doorway::new(setup, post.clone()),
            post,
            handle,
            followers: Followers::default(),
            readers: Readers::default(),
            next_word: Instant::now(),
        }
    }

    pub(crate) fn run(&mut self, inbox: &Receiver<News>) {
        loop {
            let next_word = self.followers.has_agents().then_some(self.next_word);
            let due = [self.followers.next_due(), self.doorway.due(), next_word];
            let due = due.into_iter().flatten().min();
            let news = match due {
                Some(due) => inbox.recv_timeout(due.saturating_duration_since(Instant::now())),
                None => inbox.recv().map_err(Into::into),
            };
            match news {
                Ok(News::Stop) => return,
                Ok(news) => self.hear(news),
                // Nothing came until something is due.
                Err(_) => {}
            }
            self.tend();
        }
    }

    fn tend(&mut self) {
        let now = Instant::now();
        if self.doorway.tend(now) {
            self.forget_all();
        }
        let due = self.followers.take_due(now);
        self.look(due);
        if now >= self.next_word {
            self.next_word = now + live::AGAIN;
            self.follow(self.followers.agents());
        }
        while let Some((age, read)) = self.readers.next() {
            let post = self.post.clone();
            self.handle
                .read_of(age, move |rows| post.send(News::Found(read(rows))));
        }
    }

    fn follow(&self, agents: Vec<AgentRef>) {
        if !agents.is_empty() {
            self.handle.follow(agents);
        }
    }

    /// Those who asked went with their door.
    fn forget_all(&mut self) {
        self.followers.clear();
        self.readers.clear();
    }

    fn hear(&mut self, news: News) {
        match news {
            News::Door(door, heard) => self.hear_door(door, heard),
            News::Found(found) => {
                self.readers.is_back();
                self.found(found);
            }
            News::Counted(id, cluster) => self.answer(id, Answer::Found(Json::of(&cluster))),
            News::Prepared(id, submission, accepted, made) => {
                self.prepared(id, submission, accepted, made);
            }
            News::Submitted(id, accepted, answer) => self.submitted(id, accepted, answer),
            News::Settled(caller, request) => {
                let waiting = self.followers.waiting_for(caller, request);
                self.look(waiting);
            }
            News::Piece(piece) => self.hear_piece(piece),
            News::Stop => {}
        }
    }

    fn found(&mut self, found: Found) {
        match found {
            Found::Reaction(id, met, reaction) => {
                let has_room = met.is_none_or(|met| self.doorway.met(id, met));
                match reaction {
                    Reaction::Answer(answer) => self.answer(id, answer),
                    reaction if has_room => self.react(id, reaction),
                    _ => self.answer(id, too_many()),
                }
            }
            Found::Audience(search, audience) => {
                for told in self.followers.found(search, audience) {
                    self.tell_all(&told);
                }
            }
            Found::Look(id, look) => {
                self.followers.was_looked_at(id, Instant::now());
                if let Some(look) = look {
                    self.looked(id, look);
                }
            }
        }
    }

    fn hear_door(&mut self, door: u64, heard: Heard) {
        if !self.doorway.hears(door) {
            return;
        }
        match heard {
            Heard::Ready => self.doorway.is_ready(),
            Heard::Ask { number, ask, bytes } => {
                let id = AskId { door, number };
                if !self.doorway.asked(number, bytes) {
                    self.end_door();
                } else if self.doorway.shares.begin(number, ask.signature) {
                    self.ask(id, *ask);
                } else {
                    self.answer(id, too_many());
                }
            }
            Heard::Leave(number) => {
                self.doorway.left(number);
                self.followers.remove(AskId { door, number });
            }
            Heard::Ended => self.end_door(),
        }
    }

    fn end_door(&mut self) {
        self.doorway.end();
        self.forget_all();
    }

    /// Reads the rows for someone with a good key when it is their turn, and goes on with what comes of it.
    fn read(
        &mut self,
        id: AskId,
        signature: Signature,
        look: impl FnOnce(&dyn Rows, &Visitor) -> Result<Reaction> + Send + 'static,
    ) {
        let read = move |rows: Option<&dyn Rows>| {
            let Some(rows) = rows else {
                return Found::Reaction(id, None, Reaction::Answer(Problem::ask_again().into()));
            };
            let visitor = Visitor::meet(rows, signature, now());
            let share = visitor.as_ref().ok().map(|visitor| visitor.customer);
            let reaction = visitor.and_then(|visitor| look(rows, &visitor));
            let reaction =
                reaction.unwrap_or_else(|stop| Reaction::Answer(Problem::from(stop).into()));
            Found::Reaction(id, Some((signature, share)), reaction)
        };
        let share = self.doorway.shares.of(signature);
        self.readers.add(share, (Age::Current, Box::new(read)));
    }

    fn plan(&mut self, id: AskId, signature: Signature, wanted: Wanted) {
        let handle = self.handle.clone();
        self.read(id, signature, move |rows, visitor| {
            let (submission, accepted) = changes::plan(rows, visitor, &handle, wanted)?;
            Ok(Reaction::Submit(submission, accepted))
        });
    }

    /// Plans it with the rows that this machine has, so that it doesn't wait for a round of the majority
    /// before its own.
    fn plan_here(&mut self, id: AskId, signature: Signature, wanted: Box<Wanted>) {
        let handle = self.handle.clone();
        let read = move |rows: Option<&dyn Rows>| {
            let plan = |rows| {
                let visitor = Visitor::meet(rows, signature, now())?;
                let planned = changes::plan(rows, &visitor, &handle, Wanted::clone(&wanted))?;
                Result::Ok((visitor.customer, planned))
            };
            let Some(Ok((customer, (submission, accepted)))) = rows.map(plan) else {
                return Found::Reaction(id, None, Reaction::PlanAgain(signature, wanted));
            };
            let again = Some(wanted);
            let reaction = Reaction::Submit(submission, Accepted { again, ..accepted });
            Found::Reaction(id, Some((signature, Some(customer))), reaction)
        };
        let share = self.doorway.shares.of(signature);
        self.readers.add(share, (Age::Here, Box::new(read)));
    }

    fn ask(&mut self, id: AskId, ask: Ask) {
        let Ask {
            signature,
            place,
            what,
        } = ask;
        match what {
            What::Question(question) => self.read(id, signature, move |rows, visitor| {
                questions::follow(rows, visitor, &place, question)
            }),
            What::Change {
                id: name,
                change,
                how,
            } => {
                let digest = changes::digest(&self.handle, &place, &change);
                let wanted = Wanted {
                    place,
                    id: name,
                    change,
                    digest,
                    how,
                };
                if wanted.is_checked_again() {
                    self.plan_here(id, signature, Box::new(wanted));
                } else {
                    self.plan(id, signature, wanted);
                }
            }
        }
    }

    fn react(&mut self, id: AskId, reaction: Reaction) {
        match reaction {
            Reaction::Answer(answer) => self.answer(id, answer),
            Reaction::Follow(json, follower) => {
                if !self.followers.has_room_for(&follower) {
                    let message = "too many watch this agent";
                    return self.answer(id, Problem::new(Code::TooMany, message).into());
                }
                if !self.doorway.open(id, Answer::Open(json)) {
                    return self.end_door();
                }
                if self.doorway.follows(id) {
                    // Its call may be on its way already.
                    self.follow(follower.subject.agent().into_iter().collect());
                    self.followers.add(id, follower, Instant::now());
                }
            }
            Reaction::Submit(submission, accepted) => self.prepare(id, submission, accepted),
            Reaction::PlanAgain(signature, wanted) => self.plan(id, signature, *wanted),
            Reaction::GoOn(signature, next) => self.read(id, signature, next),
            Reaction::Cluster => {
                let post = self.post.clone();
                self.handle
                    .cluster(move |cluster| post.send(News::Counted(id, cluster)));
            }
        }
    }

    /// Finds out first what the engine makes of a new program, which the command has to say.
    fn prepare(&mut self, id: AskId, submission: Box<Submission>, accepted: Accepted) {
        let Command::PutProgram { boundary, text, .. } = &submission.command else {
            return self.submit(id, submission, accepted);
        };
        let Ok(text) = String::from_utf8(text.clone()) else {
            let problem = Problem::new(Code::BadProgram, "the program isn't in UTF-8");
            return self.answer(id, problem.into());
        };
        let post = self.post.clone();
        self.handle.prepare(*boundary, text, move |made| {
            let made = made.map_err(problem_of);
            post.send(News::Prepared(id, submission, accepted, made));
        });
    }

    fn prepared(
        &mut self,
        id: AskId,
        mut submission: Box<Submission>,
        accepted: Accepted,
        made: std::result::Result<Build, Problem>,
    ) {
        let made = match made {
            Ok(made) => made,
            Err(problem) => return self.answer(id, problem.into()),
        };
        if let Command::PutProgram { build, .. } = &mut submission.command {
            *build = made;
        }
        self.submit(id, submission, accepted);
    }

    fn submit(&mut self, id: AskId, submission: Box<Submission>, accepted: Accepted) {
        if accepted.how == How::Try {
            return self.read(id, accepted.signature, move |rows, _| {
                match dry::refusal(rows, *submission, now())? {
                    None | Some(Refusal::Repeated(_)) => Ok(tried(accepted.id)),
                    Some(refusal) => {
                        let caller = accepted.signature.caller;
                        Err(visitor::refuse(rows, caller, refusal, &accepted.about))
                    }
                }
            });
        }
        let post = self.post.clone();
        self.handle.submit(*submission, move |answer| {
            post.send(News::Submitted(id, accepted, answer));
        });
    }

    fn submitted(&mut self, id: AskId, accepted: Accepted, answer: colossal_node::Answer) {
        let Accepted {
            signature,
            id: name,
            about,
            then,
            how,
            again,
        } = accepted;
        let caller = signature.caller;
        let record = match answer {
            colossal_node::Answer::Done(record) => record,
            colossal_node::Answer::Refused(refusal) => {
                if let Some(wanted) = again {
                    return self.plan(id, signature, *wanted);
                }
                return self.read(id, signature, move |rows, _| {
                    Err(visitor::refuse(rows, caller, refusal, &about))
                });
            }
            colossal_node::Answer::Busy => return self.answer(id, Problem::busy().into()),
            colossal_node::Answer::Full => return self.answer(id, Problem::full().into()),
            colossal_node::Answer::Current | colossal_node::Answer::AskAgain => {
                return self.answer(id, Problem::ask_again().into());
            }
        };
        let done = Json::of(&view::Done {
            id: name.to_string(),
            record: record.0,
        });
        match (then, how) {
            (Then::Accepted, _) => self.answer(id, Answer::Found(done)),
            (Then::Message(..), How::Make | How::Try) => self.answer(id, Answer::Open(done)),
            (Then::Message(boundary, agent), How::Follow(follow)) => {
                self.read(id, signature, move |rows, visitor| {
                    follow_message(
                        rows,
                        (visitor, signature),
                        (name, follow),
                        (boundary, &agent),
                    )
                });
            }
            (Then::Person(boundary, key), _) => self.read(id, signature, move |rows, _| {
                let person = Caller {
                    home: boundary,
                    number: record,
                };
                if looks::has_key(rows, person, key)? {
                    return Ok(Reaction::Answer(Answer::Added(person)));
                }
                let message = "the person was added, and their key was shown once and is gone";
                Err(Problem::new(Code::KeyShown, message).into())
            }),
        }
    }

    fn answer(&mut self, id: AskId, answer: Answer) {
        self.followers.remove(id);
        if !self.doorway.answer(id, answer) {
            self.end_door();
        }
    }

    fn tell(&mut self, id: AskId, live: Live) {
        if !self.doorway.tell(id, live) {
            self.end_door();
        }
    }

    /// One copy at a time, since they are many.
    fn tell_all(&mut self, told: &Told) {
        for id in &told.hearers {
            self.tell(*id, told.live.clone());
        }
    }

    fn look(&mut self, followers: Vec<(AskId, Follower)>) {
        for (id, follower) in followers {
            let signature = follower.signature;
            let look = move |rows: Option<&dyn Rows>| {
                Found::Look(id, rows.map(|rows| looks::look(rows, &follower, now())))
            };
            let share = self.doorway.shares.of(signature);
            self.readers.add(share, (Age::Current, Box::new(look)));
        }
    }

    fn looked(&mut self, id: AskId, look: Look) {
        if !self.followers.has(id) {
            return;
        }
        match look {
            Look::Same => {}
            Look::Agent(json, digest) => {
                self.followers.saw(id, digest);
                self.tell(id, Live::Agent(json));
            }
            Look::Last(answer) => self.answer(id, answer),
        }
    }

    fn hear_piece(&mut self, piece: Piece) {
        match self.followers.hear(piece) {
            Hearing::Nothing => {}
            Hearing::Tell(told) => self.tell_all(&told),
            Hearing::Ask(search, parts) => {
                for followers in parts {
                    let Some((_, first)) = followers.first() else {
                        continue;
                    };
                    let signature = first.signature;
                    let find = move |rows: Option<&dyn Rows>| {
                        let find =
                            |rows| looks::audience(rows, search.call, &followers, now()).ok();
                        Found::Audience(search, rows.and_then(find))
                    };
                    let share = self.doorway.shares.of(signature);
                    self.readers.add(share, (Age::Current, Box::new(find)));
                }
            }
        }
    }
}

fn too_many() -> Answer {
    Problem::new(Code::TooMany, "too many of your requests are under way").into()
}

/// Why a new program was turned away.
fn problem_of(fault: Fault) -> Problem {
    match fault {
        Fault::Program(why) => Problem::new(Code::BadProgram, why),
        Fault::NoWorker => Problem::busy(),
        fault @ (Fault::OtherStart | Fault::Files(_) | Fault::Damaged) => {
            Problem::new(Code::Broken, fault.to_string())
        }
    }
}

fn tried(id: RequestName) -> Reaction {
    let tried = view::Tried {
        id: id.to_string(),
        dry_run: true,
    };
    Reaction::Answer(Answer::Found(Json::of(&tried)))
}

/// Goes on about the reply to a message that was accepted.
fn follow_message(
    rows: &dyn Rows,
    (visitor, signature): (&Visitor, Signature),
    (id, follow): (RequestName, Follow),
    (boundary, agent): (BoundaryId, &Name),
) -> Result<Reaction> {
    let subject = match follow {
        Follow::Reply => Subject::Reply(id),
        Follow::Live => match looks::heard_agent(rows, visitor, boundary, agent)? {
            Some(agent) => Subject::Live(id, agent),
            None => Subject::Reply(id),
        },
    };
    let state = view::RequestState::Waiting;
    let json = Json::of(&view::Request::new(id, state));
    Ok(Reaction::Follow(json, Follower { signature, subject }))
}

#[cfg(test)]
mod tests;
