//! The talk between an author and their agent. What the agent says goes to the standard output, and what
//! happens meanwhile to the standard error: steps, calls, what programs log, and what waits for a person.
//!
//! One loop hears all of it, so nothing is printed into the middle of something else. What a person has
//! typed is for whoever waits for one, or else for the agent.

use std::collections::BTreeSet;
use std::mem;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use colossal::server::{Error, Handle, Seen};
use colossal_door::form;
use colossal_door::view::{
    Done, Failed, Needs, Page, Request, RequestState, Said, Stuck, TurnState, Why,
};
use ureq::http::Method;

use super::asked::{self, Asked};
use super::earlier::Earlier;
use super::project::Project;
use super::version::{Program, Put};
use super::words;
use crate::ask;
use crate::client::{Address, Change, Client, Speech};
use crate::failure::{Failure, Kind, Result};
use crate::screen::{self, Screen, Text, aside, dim, line, note};
use crate::serve;
use crate::stuck;
use crate::voice::Voice;

/// How often files and what waits for a person are looked at.
const AGAIN: Duration = Duration::from_millis(250);

pub(super) enum News {
    /// Someone typed this, and ended the line at this time.
    Line(String, Instant),
    /// Nobody will type any more.
    NoMoreLines,
    Seen(Seen),
    /// What the agent's model says to the first message without a reply.
    Speech(Speech),
    /// What came of that message.
    Reply(Result<Request>),
    /// The machine has ended.
    Ended(Result<(), Error>),
}

pub(super) struct Chat {
    screen: Screen,
    client: Arc<Client>,
    project: Project,
    program: Program,
    heard: Receiver<News>,
    /// Messages that the agent has, for whoever waits for their replies.
    sent: Sender<Change>,
    voice: Voice,
    cursor: Cursor,
    /// How many messages have no reply yet.
    open: usize,
    /// Whether a message will never have one.
    has_failed: bool,
    /// What waits for a person.
    stuck: Vec<Stuck>,
    asked: Asked,
    earlier: Earlier,
    /// Why calls of the open turn didn't go out, as far as it was said.
    refused: BTreeSet<String>,
    next_look: Instant,
    typing: Typing,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Typing {
    GoesOn,
    /// Nobody will type any more, but someone may still wait for a reply.
    Over,
    /// The machine was asked to end.
    Left,
}

/// Waits for the replies to one message after the other, as the agent gives them. Each is sent once more
/// under its id, which changes nothing.
fn wait_for_replies(client: Arc<Client>, news: Sender<News>) -> Sender<Change> {
    let (sent, messages) = channel::<Change>();
    thread::spawn(move || {
        for message in messages {
            let tell = |speech| {
                // If nobody listens any more, the program is about to end.
                let _ = news.send(News::Speech(speech));
            };
            let reply = client.follow(&message, || Ok(None), || (), tell);
            let _ = news.send(News::Reply(reply));
        }
    });
    sent
}

/// Where the next letter would go.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Cursor {
    /// To the start of a line.
    Start,
    /// Behind what the agent has said so far.
    Words,
    /// Behind a question for the person.
    Prompt,
}

impl Chat {
    pub(super) fn new(
        screen: Screen,
        client: Arc<Client>,
        project: Project,
        (news, heard): (Sender<News>, Receiver<News>),
    ) -> Result<Self> {
        let earlier = Earlier::find(&client, &project.name)?;
        Ok(Self {
            screen,
            program: Program::new(client.clone(), project.name.clone()),
            project,
            heard,
            sent: wait_for_replies(client.clone(), news),
            client,
            voice: Voice::new(screen),
            cursor: Cursor::Start,
            open: 0,
            has_failed: false,
            stuck: Vec::new(),
            asked: Asked::Nothing,
            earlier,
            refused: BTreeSet::new(),
            next_look: Instant::now(),
            typing: Typing::GoesOn,
        })
    }

    /// Talks until the machine ends, which is asked to once nobody has anything to say any more.
    pub(super) fn run(mut self, machine: &Handle) -> Result<()> {
        let mut end = Ok(());
        self.renew();
        self.look();
        loop {
            self.prompt();
            match self.heard.recv_timeout(AGAIN) {
                Ok(News::Ended(how)) => {
                    return how.map_err(|error| serve::explain(&error)).and(end);
                }
                Ok(news) => self.hear(news),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => unreachable!("this has a sender, too"),
            }
            if self.typing == Typing::Left {
                continue;
            }
            if self.next_look <= Instant::now() {
                self.next_look = Instant::now() + AGAIN;
                if self.project.has_changed() {
                    self.renew();
                }
                self.look();
            }
            if self.typing == Typing::Over
                && let Some(how) = self.is_done()
            {
                end = how;
                self.typing = Typing::Left;
                machine.leave();
            }
        }
    }

    /// Whether to leave now that nobody types any more. If a script did, it still waits for the replies.
    fn is_done(&self) -> Option<Result<()>> {
        if ask::is_someone_there() || (self.open == 0 && !self.has_failed) {
            return Some(Ok(()));
        }
        if self.open == 0 {
            let what = "not every message has a reply";
            let next = "What happened to it is above.";
            return Some(Err(Failure::new(Kind::Failed, what, next)));
        }
        self.waiting().map(|_| {
            let what = "the agent waits for a person, and nobody is there";
            Err(Failure::new(
                Kind::Waiting,
                what,
                "Start this again at a terminal.",
            ))
        })
    }

    fn hear(&mut self, news: News) {
        match news {
            News::Line(text, typed) => {
                self.cursor = Cursor::Start;
                if let Err(failure) = self.read(&text, typed) {
                    self.has_failed = true;
                    self.tell(failure.to_string());
                }
            }
            News::NoMoreLines => self.typing = Typing::Over,
            News::Seen(seen) => self.see(&seen),
            News::Speech(speech) => {
                if self.cursor == Cursor::Prompt {
                    self.begin_line();
                }
                self.voice.hear(&speech);
                if self.voice.has_begun() {
                    self.cursor = Cursor::Words;
                }
            }
            News::Reply(reply) => {
                self.open -= 1;
                self.refused.clear();
                self.has_failed |= !matches!(
                    &reply,
                    Ok(Request {
                        state: RequestState::Answered { .. },
                        ..
                    })
                );
                match reply {
                    Ok(request) => self.reply(&request),
                    Err(failure) => self.tell(failure.to_string()),
                }
            }
            News::Ended(_) => unreachable!("the loop hears it itself"),
        }
    }

    /// Makes a version of what the files say now.
    fn renew(&mut self) {
        let script = self.project.bundle();
        let put = script.and_then(|script| Ok((self.program.put(&script)?, script)));
        let (put, script) = match put {
            Ok(put) => put,
            Err(failure) => return self.tell(failure.to_string()),
        };
        for warning in &script.warnings {
            self.tell(warning.trim_end());
        }
        let (name, file) = (line(&self.program.name), self.project.shown());
        self.tell(match put {
            Put::First => format!(
                "{name} is ready. Write to it, or change {file}: what you save counts from your next message on."
            ),
            Put::Next(version) if self.open == 0 => format!("{name} has version {version} now."),
            Put::Next(version) => format!(
                "{name} has version {version} from your next message on. What it does now ends as it began."
            ),
            Put::Same => format!("{file} was saved, and {name} is the same as before."),
        });
        match self.program.missing(&script).and_then(|missing| {
            self.resume()?;
            Ok(missing)
        }) {
            Ok(None) => {}
            Ok(Some(missing)) => self.tell(missing),
            Err(failure) => self.tell(failure.to_string()),
        }
    }

    /// Hands on what a person typed at this time.
    fn read(&mut self, text: &str, typed: Instant) -> Result<()> {
        if matches!(self.asked, Asked::Need(..)) {
            // It may have gone just now.
            self.look();
        }
        let is_empty = text.trim().is_empty();
        let (stuck, shown) = match mem::replace(&mut self.asked, Asked::Nothing) {
            Asked::Need(stuck, shown) => (stuck, shown),
            Asked::Gone if !is_empty => {
                self.tell("Nobody waits for that any more, so it counts for nothing.");
                return Ok(());
            }
            Asked::Nothing | Asked::Message if !is_empty => return self.write(text),
            Asked::Nothing | Asked::Message | Asked::Gone => return Ok(()),
        };
        let change = if is_empty {
            None
        } else if typed < shown {
            self.tell("You wrote that before you were asked, so it counts for nothing.");
            None
        } else {
            asked::answer(&stuck.needs, text)
        };
        let Some(change) = change else {
            // The same is asked again.
            self.asked = Asked::Need(stuck, shown);
            return Ok(());
        };
        self.client.make::<Done>(&change)?;
        self.look();
        Ok(())
    }

    /// Writes to the agent, whose reply comes as news.
    fn write(&mut self, text: &str) -> Result<()> {
        if self.program.version.is_none() {
            let next = format!("Correct what is wrong, and save {}.", self.project.shown());
            return Err(Failure::here("nothing runs yet", next));
        }
        self.resume()?;
        let name = &*self.program.name;
        let message = form::Message {
            text: Said::text(text),
            program: Some(name.to_owned()),
            limits: None,
        };
        let address = Address::new(["agents", name, "messages"]);
        let change = Change::with(Method::POST, address, &message);
        self.client.make::<Done>(&change)?;
        self.open += 1;
        let is_heard = self.sent.send(change);
        is_heard.expect("the thread ends after this");
        Ok(())
    }

    /// An agent that is held, since it failed too often, would keep a message waiting.
    fn resume(&mut self) -> Result<()> {
        let name = &self.program.name;
        let is_held = |stuck: &Stuck| {
            let is_own = stuck.agent == *name && stuck.place.is_empty();
            is_own && matches!(stuck.needs, Needs::Resume { .. })
        };
        if self.stuck.iter().any(is_held) {
            let address = Address::new(["agents", name, "resume"]);
            self.client
                .make::<Done>(&Change::new(Method::POST, address))?;
            self.stuck.retain(|stuck| !is_held(stuck));
        }
        Ok(())
    }

    fn see(&mut self, seen: &Seen) {
        let name = &self.program.name;
        let text = match seen {
            Seen::Step(step) => {
                // It may have asked for something that a person has to know.
                self.next_look = Instant::now();
                let trouble = step.trouble.as_ref();
                let trouble = trouble.map(|why| aside(&self.project.in_its_lines(why)));
                words::step(step, name, trouble.as_deref())
            }
            Seen::Call(call) => words::call(call, name),
            Seen::Missed(count) => format!("  … {count} steps and calls are left out here"),
        };
        self.tell(dim(text));
    }

    /// Shows what waits for a person, and what didn't go out.
    fn look(&mut self) {
        // While the machine ends it may say nothing.
        let Ok(Page { items, .. }) = self.client.get::<Page<Stuck>>(&Address::new(["stuck"]))
        else {
            return;
        };
        let before = mem::replace(&mut self.stuck, items);
        if let Asked::Need(asked, _) = &self.asked
            && !self.stuck.contains(asked)
        {
            let gone = format!("{} doesn't wait for that any more.", line(&asked.agent));
            self.asked = Asked::Gone;
            self.tell(gone);
        }
        let new = self.stuck.iter().filter(|it| !before.contains(it));
        let new: Vec<_> = new.filter_map(|it| self.about(it)).collect();
        for text in new {
            self.tell(text);
        }
        self.catch_up();
        if self.open == 0 {
            return;
        }
        let why = Address::new(["agents", &self.program.name, "why"]);
        let Ok(Why { refused, .. }) = self.client.get(&why) else {
            return;
        };
        for refused in refused {
            if self.refused.insert(refused.reason.clone()) {
                self.tell(format!("A call didn't go out:{}", aside(&refused.reason)));
            }
        }
    }

    /// Shows replies that someone wanted who has ended this since.
    fn catch_up(&mut self) {
        let ended = self.earlier.take_ended(&self.client, &self.program.name);
        // It is looked at again.
        for turn in ended.unwrap_or_default() {
            match &turn.state {
                TurnState::Done { reply } => {
                    self.begin_line();
                    self.screen.show(&turn, |_| reply.to_text());
                }
                TurnState::Failed(failed) => self.tell_failed(failed),
                TurnState::Open { .. } => {}
            }
        }
    }

    fn tell_failed(&mut self, failed: &Failed) {
        let reason = aside(&self.project.in_its_lines(&failed.reason));
        self.tell(format!(
            "The turn failed, and changed nothing that it keeps:{reason}"
        ));
    }

    /// What to say of it at once. A question is shown when it is its turn.
    fn about(&self, stuck: &Stuck) -> Option<String> {
        let what = stuck::words(stuck);
        match &stuck.needs {
            Needs::Answer { .. } | Needs::Decide { .. } if !ask::is_someone_there() => Some(what),
            Needs::Answer { .. } | Needs::Decide { .. } => {
                let agent = line(&stuck.agent);
                let is_waiting = matches!(self.asked, Asked::Message);
                is_waiting.then(|| format!("{agent} needs you. Press Enter to see what for."))
            }
            Needs::Resume { .. } => {
                let file = self.project.shown();
                Some(format!(
                    "{what} It goes on when you save {file} or write to it."
                ))
            }
            Needs::Settle { call, .. } => Some(format!(
                "{what}\nLook it up there. `colossal settle {call} --cluster dev` takes what you find out, and \
                 `colossal settle --help` shows how."
            )),
        }
    }

    fn reply(&mut self, request: &Request) {
        let heard = mem::replace(&mut self.voice, Voice::new(self.screen)).end();
        if self.cursor == Cursor::Words {
            self.begin_line();
        }
        match &request.state {
            RequestState::Answered { reply } => {
                let text = reply.to_text();
                if heard.is_none_or(|heard| heard.trim() != text.trim()) {
                    self.begin_line();
                    self.screen.show(request, |_| text);
                }
            }
            RequestState::Failed(failed) => self.tell_failed(failed),
            RequestState::PutAside => self.tell("Nobody will answer: a person ended the turn."),
            RequestState::Deleted => self.tell("Nobody will answer: the agent was deleted."),
            RequestState::Done | RequestState::Waiting => {}
        }
    }

    /// The first that a line of text can help.
    fn waiting(&self) -> Option<&Stuck> {
        self.stuck.iter().find(|stuck| asked::needs_a_line(stuck))
    }

    /// Asks for the next line, if it is a person's turn.
    fn prompt(&mut self) {
        if self.typing != Typing::GoesOn || !ask::is_someone_there() {
            return;
        }
        if matches!(self.asked, Asked::Nothing) {
            if let Some(next) = self.waiting().cloned() {
                self.tell(stuck::words(&next));
                self.asked = Asked::Need(next.into(), Instant::now());
            } else if self.open == 0 {
                self.asked = Asked::Message;
            }
        }
        if let Some(words) = self.asked.prompt()
            && self.cursor == Cursor::Start
        {
            screen::ask(words);
            self.cursor = Cursor::Prompt;
        }
    }

    fn begin_line(&mut self) {
        match self.cursor {
            Cursor::Start => {}
            Cursor::Words => drop(self.screen.say("\n")),
            Cursor::Prompt => note(""),
        }
        self.cursor = Cursor::Start;
    }

    fn tell(&mut self, text: impl Into<Text>) {
        self.begin_line();
        note(text);
    }
}
