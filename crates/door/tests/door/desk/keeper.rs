//! The loop of a desk: every ask from its first reading of the rows to its last answer.

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::time::Instant;

use colossal_core::{BoundaryId, Caller, Command, Digest, Name, Right, Rows};
use colossal_door::{
    Answer, Ask, Change, Code, Follow, Heard, How, Json, Live, Path, Problem, Question,
    RequestName, Signature, ToolSecret, What, view,
};
use colossal_node::Submission;

use crate::world::Handle;

use super::changes::{self, Plan, Then};
use super::doorway::{Doorway, Setup};
use super::followers::{AskId, Follower, Followers, Heard as Hearing, Piece, Subject};
use super::looks::{self, Look};
use super::visitor::{self, Result, Visitor};
use super::{Accepted, Machines, News, Post, Reaction, clock, dry, questions};

/// Followers that one read looks at.
const LOOKS: usize = 500;

pub(crate) struct Keeper {
    post: Post,
    handle: Handle,
    machines: Machines,
    doorway: Doorway,
    followers: Followers,
    tool_keys: BTreeMap<(BoundaryId, Name), ToolSecret>,
}

impl Keeper {
    pub(crate) fn new(post: Post, handle: Handle, machines: Machines, setup: Setup) -> Self {
        Self {
            doorway: Doorway::new(setup, post.clone()),
            post,
            handle,
            machines,
            followers: Followers::default(),
            tool_keys: BTreeMap::new(),
        }
    }

    pub(crate) fn run(&mut self, inbox: &Receiver<News>) {
        loop {
            let due = [self.followers.next_due(), self.doorway.due()];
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
            self.followers.clear();
        }
        let due = self.followers.take_due(now, LOOKS);
        self.look(due);
    }

    fn hear(&mut self, news: News) {
        match news {
            News::Door(door, heard) => self.hear_door(door, heard),
            News::Came(id, reaction) => self.react(id, reaction),
            News::Prepared(id, submission, accepted, made) => {
                self.prepared(id, submission, accepted, made);
            }
            News::Submitted(id, accepted, answer) => self.submitted(id, accepted, answer),
            News::Settled(caller, request) => {
                let waiting = self.followers.waiting_for(caller, request);
                self.look(waiting);
            }
            News::Piece(piece) => self.hear_piece(piece),
            News::Audience(call, audience) => {
                for (id, live) in self.followers.found(call, audience) {
                    self.tell(id, live);
                }
            }
            News::Looked(looks) => {
                for (id, look) in looks {
                    self.looked(id, look);
                }
            }
            News::Process(answer) => {
                let _ = answer.send(self.doorway.id());
            }
            News::Stop => {}
        }
    }

    fn hear_door(&mut self, door: u64, heard: Heard) {
        // The last words of one that was ended.
        if !self.doorway.is_current(door) {
            return;
        }
        match heard {
            Heard::Ready => self.doorway.is_ready(),
            Heard::Ask(number, ask) => {
                if self.doorway.asked(number) {
                    self.ask(AskId { door, number }, *ask);
                } else {
                    self.end_door();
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
        self.followers.clear();
    }

    /// Reads the rows for someone, and goes on with what comes of it.
    fn read(&self, id: AskId, look: impl FnOnce(&dyn Rows) -> Result<Reaction> + Send + 'static) {
        let post = self.post.clone();
        self.handle.read(move |rows| {
            let reaction = match rows.map(look) {
                None => Reaction::Answer(Problem::ask_again().into()),
                Some(Ok(reaction)) => reaction,
                Some(Err(stop)) => Reaction::Answer(Problem::from(stop).into()),
            };
            post.send(News::Came(id, reaction));
        });
    }

    fn ask(&self, id: AskId, ask: Ask) {
        let Ask {
            signature,
            place,
            what,
        } = ask;
        let machines = self.machines.clone();
        match what {
            What::Question(question) => self.read(id, move |rows| {
                let visitor = Visitor::meet(rows, signature, clock())?;
                question_of(rows, (&visitor, signature), &place, question, &machines)
            }),
            What::Change {
                id: name,
                change,
                how,
            } => self.read(id, move |rows| {
                let visitor = Visitor::meet(rows, signature, clock())?;
                if how == How::Follow(Follow::Live) {
                    visitor.check(Right::Read)?;
                }
                plan(rows, &visitor, place, (name, change), (signature, how))
            }),
        }
    }

    fn react(&mut self, id: AskId, reaction: Reaction) {
        match reaction {
            Reaction::Answer(answer) => self.answer(id, answer),
            Reaction::Follow(json, follower) => {
                if !self.doorway.open(id, Answer::Open(json)) {
                    return self.end_door();
                }
                self.followers.add(id, follower, Instant::now());
            }
            Reaction::Submit(submission, accepted) => self.prepare(id, submission, accepted),
            Reaction::ToolKey(name, boundary, tool, key) => {
                let place = (boundary, tool);
                match key {
                    Some(key) => self.tool_keys.insert(place, key),
                    None => self.tool_keys.remove(&place),
                };
                let done = view::Done {
                    id: name.to_string(),
                    record: 0,
                };
                self.answer(id, Answer::Found(Json::of(&done)));
            }
        }
    }

    /// Finds out first what a new program's start is like, which the command has to say.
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
            post.send(News::Prepared(id, submission, accepted, made));
        });
    }

    fn prepared(
        &mut self,
        id: AskId,
        mut submission: Box<Submission>,
        accepted: Accepted,
        made: std::result::Result<Digest, String>,
    ) {
        let made = match made {
            Ok(made) => made,
            Err(error) => {
                return self.answer(id, Problem::new(Code::BadProgram, error).into());
            }
        };
        if let Command::PutProgram { start, .. } = &mut submission.command {
            *start = made;
        }
        self.submit(id, submission, accepted);
    }

    fn submit(&self, id: AskId, submission: Box<Submission>, accepted: Accepted) {
        if accepted.how == How::Try {
            return self.read(id, move |rows| {
                match dry::refusal(rows, *submission, clock())? {
                    None | Some(colossal_core::Refusal::Repeated(_)) => Ok(tried(accepted.id)),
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
        } = accepted;
        let caller = signature.caller;
        let record = match answer {
            colossal_node::Answer::Done(record) => record,
            colossal_node::Answer::Refused(refusal) => {
                return self.read(id, move |rows| {
                    Err(visitor::refuse(rows, caller, refusal, &about))
                });
            }
            colossal_node::Answer::Busy => return self.answer(id, Problem::busy().into()),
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
            (Then::Message(boundary, agent), How::Follow(follow)) => self.read(id, move |rows| {
                follow_message(rows, signature, (name, follow), (boundary, &agent))
            }),
            (Then::Person(boundary, key), _) => self.read(id, move |rows| {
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

    fn look(&self, followers: Vec<(AskId, Follower)>) {
        if followers.is_empty() {
            return;
        }
        let post = self.post.clone();
        self.handle.read(move |rows| {
            // Else they are looked at the next time.
            if let Some(rows) = rows {
                let now = clock();
                let looks = followers.into_iter();
                let looks = looks.map(|(id, follower)| (id, looks::look(rows, &follower, now)));
                post.send(News::Looked(looks.collect()));
            }
        });
    }

    fn looked(&mut self, id: AskId, look: Look) {
        if !self.followers.has(id) {
            return;
        }
        match look {
            Look::Same => {}
            Look::Agent(json) => {
                self.followers.saw(id, json.clone());
                self.tell(id, Live::Agent(json));
            }
            Look::Last(answer) => self.answer(id, answer),
        }
    }

    fn hear_piece(&mut self, piece: Piece) {
        self.post.pieces.fetch_sub(1, Ordering::Relaxed);
        let call = piece.attempt.call;
        match self.followers.hear(piece) {
            Hearing::Nothing => {}
            Hearing::Tell(told) => {
                for (id, live) in told {
                    self.tell(id, live);
                }
            }
            Hearing::Ask(followers) => {
                let post = self.post.clone();
                self.handle.read(move |rows| {
                    // Without rows the call stays unheard, and everyone gets the whole reply.
                    if let Some(rows) = rows
                        && let Ok(audience) = looks::audience(rows, call, &followers, clock())
                    {
                        post.send(News::Audience(call, audience));
                    }
                });
            }
        }
    }
}

fn question_of(
    rows: &dyn Rows,
    (visitor, signature): (&Visitor, Signature),
    path: &Path,
    question: Question,
    machines: &Machines,
) -> Result<Reaction> {
    let subject = match &question {
        Question::Reply(name) => match questions::state_of(rows, visitor.caller, name.id())? {
            Some(view::RequestState::Waiting) => Some(Subject::Reply(*name)),
            Some(_) | None => None,
        },
        Question::Watch(name) => {
            visitor.check(Right::Read)?;
            let inside = visitor.find_inside(rows, Right::Read, path)?;
            let agent = visitor::find_agent(rows, &inside, name)?;
            Some(Subject::Agent(agent, Json(Vec::new())))
        }
        _ => None,
    };
    let answer = questions::answer(rows, visitor, path, question, machines)?;
    Ok(match (subject, answer) {
        (Some(subject), Answer::Found(json)) => {
            let subject = match subject {
                Subject::Agent(agent, _) => Subject::Agent(agent, json.clone()),
                other => other,
            };
            Reaction::Follow(json, Follower { signature, subject })
        }
        (_, answer) => Reaction::Answer(answer),
    })
}

fn plan(
    rows: &dyn Rows,
    visitor: &Visitor,
    path: Path,
    (id, change): (RequestName, Change),
    (signature, how): (Signature, How),
) -> Result<Reaction> {
    Ok(match changes::plan(rows, visitor, path, (id, change))? {
        Plan::Submit {
            submission,
            about,
            then,
        } => {
            let accepted = Accepted {
                signature,
                id,
                about,
                then,
                how,
            };
            Reaction::Submit(submission, accepted)
        }
        Plan::ToolKey(..) if how == How::Try => tried(id),
        Plan::ToolKey(boundary, tool, key) => Reaction::ToolKey(id, boundary, tool, key),
    })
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
    signature: Signature,
    (id, follow): (RequestName, Follow),
    (boundary, agent): (BoundaryId, &Name),
) -> Result<Reaction> {
    let visitor = Visitor::meet(rows, signature, clock())?;
    let subject = match follow {
        Follow::Reply => Subject::Reply(id),
        Follow::Live => match looks::heard_agent(rows, &visitor, boundary, agent)? {
            Some(agent) => Subject::Live(id, agent),
            None => Subject::Reply(id),
        },
    };
    let state = view::RequestState::Waiting;
    let json = Json::of(&view::Request::new(id, state));
    Ok(Reaction::Follow(json, Follower { signature, subject }))
}
