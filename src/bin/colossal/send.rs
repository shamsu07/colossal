//! `colossal send AGENT TEXT` writes to an agent and shows its reply. While it waits, it shows what
//! models say to the agent, too.
//!
//! The message has an id, so whoever sends it again under the same one hears the same reply, and the
//! agent gets it once. The cluster takes an id for an hour. After that it still says what became of the
//! message, but only to who asks for just that.

use std::cell::Cell;
use std::io::{self, Read as _};
use std::time::{Duration, Instant};
use std::{process, thread};

use colossal_door::Code;
use colossal_door::form::Message;
use colossal_door::view::{Done, FailedWhy, Request, RequestState, Said};
use serde_json::json;
use signal_hook::consts::SIGINT;
use signal_hook::iterator::Signals;
use ureq::http::Method;

use crate::arguments::Arguments;
use crate::ask;
use crate::client::{Address, Change, Client};
use crate::failure::{Failure, Kind, Result};
use crate::paused;
use crate::screen::{Screen, aside, line, note};
use crate::shell::suggest;
use crate::voice::Voice;

/// How long one question for a reply waits for it, in seconds.
const WAIT: u64 = 30;

pub(crate) fn run(arguments: &Arguments, screen: Screen) -> Result<()> {
    let client = Client::open(arguments)?;
    let agent = arguments.value("AGENT");
    let message = Message {
        text: said(arguments.value("TEXT"))?,
        program: arguments.get("--program").map(str::to_owned),
        limits: None,
    };
    let address = Address::new(["agents", agent, "messages"]).inside(arguments.get("--in"));
    let mut change = Change::with(Method::POST, address, &message);
    if let Some(id) = arguments.get("--id") {
        let wrong = |error| Failure::typing(format!("--id: {error}"), "Take one that `send` said.");
        change.id = id.parse().map_err(wrong)?;
    }
    let until = match arguments.get("--wait") {
        None => None,
        Some(seconds) => {
            let wrong =
                |_| Failure::typing("--wait takes a number of seconds", "0 waits for nothing.");
            Some(Instant::now() + Duration::from_secs(seconds.parse().map_err(wrong)?))
        }
    };
    let sent = Sent {
        arguments,
        change,
        screen,
        is_taken: Cell::new(false),
    };
    if arguments.get("--wait") == Some("0") {
        let has_it = || format!("{} has it. {}", line(agent), sent.later());
        match client.make::<Done>(&sent.change) {
            Ok(done) => screen.show(&done, |_| has_it()),
            Err(failure) if is_too_old(&failure) => {
                screen.show(&sent.look(&client, 0)?, |_| has_it());
            }
            Err(failure) => return Err(sent.doubt(failure)),
        }
        return Ok(());
    }
    if ask::is_someone_there() {
        sent.say_goodbye();
    }
    let mut voice = Voice::new(screen);
    let request = sent.hear(&client, until, &mut voice);
    let heard = voice.end();
    if heard.is_some() {
        screen.say("\n");
    }
    let request = request?;
    let reply = sent.reply(&request)?.to_text();
    if heard.is_none_or(|heard| heard.trim() != reply.trim()) {
        screen.show(&request, |_| reply);
    }
    Ok(())
}

/// A message on its way.
struct Sent<'a> {
    arguments: &'a Arguments,
    change: Change,
    screen: Screen,
    /// Whether it is known that the cluster has it.
    is_taken: Cell<bool>,
}

/// Whether the cluster doesn't take the id any more.
fn is_too_old(failure: &Failure) -> bool {
    failure.code == Code::RequestExpired.word()
}

impl Sent<'_> {
    /// Waits until nothing more can become of it.
    fn hear(&self, client: &Client, until: Option<Instant>, voice: &mut Voice) -> Result<Request> {
        let left = || self.left(until);
        let taken = || self.look_around(client);
        match client.follow(&self.change, left, taken, |speech| voice.hear(&speech)) {
            Err(failure) if is_too_old(&failure) => self.wait(client, until),
            heard => heard.map_err(|failure| self.doubt(failure)),
        }
    }

    /// Says once if a reply can't come because everything there is paused.
    fn look_around(&self, client: &Client) {
        if self.is_taken.replace(true) {
            return;
        }
        // Whoever may only write can't be told, and waits all the same.
        let paused = paused::find(client, self.arguments.get("--in"));
        if let Ok(Some(paused)) = paused {
            let agent = line(self.agent());
            let words = |_: &_| {
                let why = paused::describe(self.arguments, &paused);
                format!("{agent} has it, and can't answer yet. {why}")
            };
            self.screen.tell(&json!({ "paused": paused }), words);
        }
    }

    /// How long someone still wants to wait. It is an error if that is over.
    fn left(&self, until: Option<Instant>) -> Result<Option<Duration>> {
        let left = until.map(|until| until.saturating_duration_since(Instant::now()));
        if left.is_some_and(|left| left.is_zero()) {
            return Err(self.waiting());
        }
        Ok(left)
    }

    /// The same as [`Self::hear`], but sends nothing, and hears only the end.
    fn wait(&self, client: &Client, until: Option<Instant>) -> Result<Request> {
        loop {
            let left = self.left(until)?.map(|left| left.as_secs().max(1));
            let request = self.look(client, left.unwrap_or(WAIT).min(WAIT))?;
            if request.state != RequestState::Waiting {
                return Ok(request);
            }
            self.look_around(client);
        }
    }

    /// Asks what became of the message, and waits so many seconds for its end.
    fn look(&self, client: &Client, seconds: u64) -> Result<Request> {
        let id = self.change.id.to_string();
        let address = Address::new(["requests", &id]).with("wait", &seconds.to_string());
        client.get(&address).map_err(|failure| {
            if failure.kind != Kind::Missing {
                return self.doubt(failure);
            }
            let agent = line(self.agent());
            let what = format!("nobody can tell any more whether {agent} got this message");
            let look = self.suggest("agent").map_or_else(String::new, |command| {
                format!(" `{command}` shows its last turns.")
            });
            let next =
                format!("Its id is over an hour old, and a reply is kept for an hour.{look}");
            Failure::new(Kind::Missing, what, next)
        })
    }

    fn agent(&self) -> &str {
        self.arguments.value("AGENT")
    }

    fn suggest(&self, command: &str) -> Option<String> {
        let place = self.arguments.get("--in");
        suggest(self.arguments, command, self.agent(), place)
    }

    fn reply<'a>(&self, request: &'a Request) -> Result<&'a Said> {
        let agent = line(self.agent());
        let what = match &request.state {
            RequestState::Answered { reply } => return Ok(reply),
            RequestState::Failed(failed) => {
                let what = format!("the turn of {agent} failed:{}", aside(&failed.reason));
                let why = self
                    .suggest("why")
                    .map_or_else(String::new, |command| format!(" `{command}` may say more."));
                let next = format!("What it kept is as before.{why}");
                let code = match failed.why {
                    FailedWhy::Threw => "threw",
                    FailedWhy::Broke => "broke",
                    FailedWhy::Ended => "ended",
                    FailedWhy::Outdated => "outdated",
                    FailedWhy::OtherEngine => "other_engine",
                };
                return Err(Failure {
                    code,
                    ..Failure::new(Kind::Failed, what, next)
                });
            }
            RequestState::PutAside => "a person ended its turn, or the agent",
            RequestState::Deleted => "the agent was deleted",
            RequestState::Done | RequestState::Waiting => return Err(self.waiting()),
        };
        let what = format!("{agent} won't answer: {what}");
        Err(Failure::new(
            Kind::Failed,
            what,
            "Send it again if it still matters.",
        ))
    }

    fn waiting(&self) -> Failure {
        let what = format!("{} hasn't answered yet", line(self.agent()));
        Failure::new(Kind::Waiting, what, self.later())
    }

    fn later(&self) -> String {
        let id = self.change.id;
        format!("The same command with `--id {id}` hears the reply, and sends nothing twice.")
    }

    /// If no machine could say, the message may be there.
    fn doubt(&self, failure: Failure) -> Failure {
        match failure.kind {
            Kind::Away => Failure {
                next: format!("It may have the message all the same. {}", self.later()),
                ..failure
            },
            Kind::Here
            | Kind::Typing
            | Kind::Denied
            | Kind::Missing
            | Kind::Refused
            | Kind::Failed
            | Kind::Waiting => failure,
        }
    }

    /// Whoever stops waiting with Ctrl-C hears how to come back.
    fn say_goodbye(&self) {
        let (screen, waiting) = (self.screen, self.waiting());
        let Ok(mut signals) = Signals::new([SIGINT]) else {
            return;
        };
        thread::spawn(move || {
            if signals.forever().next().is_some() {
                note("");
                screen.fail(&waiting);
                process::exit(waiting.kind.exit_code().into());
            }
        });
    }
}

/// What someone typed, or what comes in if they typed `-`.
pub(crate) fn said(word: &str) -> Result<Said> {
    if word != "-" {
        return Ok(Said::text(word));
    }
    let mut text = String::new();
    io::stdin().read_to_string(&mut text).map_err(|error| {
        let what = format!("what comes in can't be read: {error}");
        Failure::here(what, "It has to be text in UTF-8.")
    })?;
    Ok(Said::text(text.trim_end_matches('\n')))
}
