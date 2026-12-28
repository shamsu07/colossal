//! What agents' programs log, as lines of JSON on the standard output, where Docker and systemd collect
//! them. What the machine itself has to say goes to the standard error.

use std::io;
use std::sync::mpsc::{Receiver, channel, sync_channel};
use std::thread;
use std::time::Duration;

use colossal::server::{Scope, Seen, Watch};
use serde::Serialize;

use crate::screen;

/// A step logs 64 KB at most, so these take up 16 MB.
const ROOM: usize = 256;
/// How long the last lines may take when the machine has left.
const LAST_ONES: Duration = Duration::from_secs(1);

#[derive(Serialize)]
struct Line<'a> {
    /// From the outermost one, which has no name.
    boundary: &'a str,
    program: &'a str,
    version: u64,
    agent: &'a str,
    turn: u64,
    step: u32,
    #[serde(flatten)]
    said: Said<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Said<'a> {
    Text(&'a str),
    /// Why the step came to nothing.
    Trouble(&'a str),
}

/// So many steps were left out here, since nobody took their lines in time.
#[derive(Serialize)]
struct Missed {
    missed: u64,
}

/// Ends when nobody logs any more and everything is printed.
pub(super) struct Printer(Receiver<()>);

impl Printer {
    pub(super) fn start() -> (Watch, Self) {
        let (seen, news) = sync_channel(ROOM);
        let (has_ended, end) = channel();
        thread::spawn(move || {
            // Without a reader there is nothing left to do, and the machine goes on.
            let _ = news.iter().try_for_each(|seen| print(&seen));
            drop(has_ended);
        });
        let scope = Scope::Logs;
        (Watch { scope, seen }, Self(end))
    }

    pub(super) fn end(self) {
        let _ = self.0.recv_timeout(LAST_ONES);
    }
}

fn print(seen: &Seen) -> io::Result<()> {
    match seen {
        Seen::Step(step) => {
            let texts = step.lines.iter().map(|text| Said::Text(text));
            let trouble = step.trouble.iter().map(|why| Said::Trouble(why));
            let boundary = step.at.boundary.to_string();
            let mut all = texts.chain(trouble).map(|said| Line {
                boundary: &boundary,
                program: &step.program.0,
                version: step.version,
                agent: &step.at.agent.0,
                turn: step.at.turn,
                step: step.at.step,
                said,
            });
            all.try_for_each(|line| screen::log(&line))
        }
        Seen::Missed(missed) => screen::log(&Missed { missed: *missed }),
        // It wasn't asked for.
        Seen::Call(_) => Ok(()),
    }
}
