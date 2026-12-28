//! `colossal dev FILE`: from an agent's file to a talk with the agent, on one computer that has nothing
//! but Node.js. A whole machine runs inside of this program, in a [directory of its own](folder), and
//! each save of a file of the agent makes a new version.

use std::io::{self, BufRead as _, BufReader};
use std::sync::Arc;
use std::sync::mpsc::{Sender, channel, sync_channel};
use std::thread;
use std::time::Instant;

use colossal::server::{Error, Scope, Server, Watch};
use colossal_door::Hash;

use crate::arguments::Arguments;
use crate::client::Client;
use crate::failure::{Failure, Result};
use crate::screen::{Screen, note};
use crate::serve;

mod asked;
mod chat;
mod earlier;
mod folder;
mod made_up;
mod models;
mod project;
mod version;
mod words;

use chat::{Chat, News};
use folder::Folder;
use project::Project;

/// As much as a busy turn may do while the terminal is slow.
const ROOM: usize = 1_000;

pub(crate) fn run(arguments: &Arguments, screen: Screen) -> Result<()> {
    let project = Project::open(arguments)?;
    let mut folder = Folder::open()?;
    let (seen, watched) = sync_channel(ROOM);
    let scope = Scope::Everything;
    let (server, first) = start(&mut folder, &Watch { scope, seen })?;
    let handle = server.handle();
    let (news, heard) = channel();
    let end = news.clone();
    thread::spawn(move || {
        // Whoever would hear it has ended.
        let _ = end.send(News::Ended(server.run()));
    });
    serve::leave_when_asked(handle.clone())?;
    serve::begin(&handle, first, true);
    let client = Arc::new(Client::new(folder.tell()?)?);
    let made_up = made_up::start().map_err(|error| {
        let what = format!("the made-up model can't listen at 127.0.0.1: {error}");
        Failure::here(what, "Try again.")
    })?;
    note(models::settle(&client, made_up, &project.shown())?);
    hand_on(watched.into_iter().map(News::Seen), news.clone());
    let lines = BufReader::new(io::stdin())
        .lines()
        .map_while(io::Result::ok);
    hand_on(
        lines
            .map(|line| News::Line(line, Instant::now()))
            .chain([News::NoMoreLines]),
        news.clone(),
    );
    Chat::new(screen, client, project, (news, heard))?.run(&handle)
}

/// Starts the machine, whose door goes where nobody else listens. Returns the hash of its person's key,
/// too.
fn start(folder: &mut Folder, watch: &Watch) -> Result<(Server, Hash)> {
    loop {
        folder.find_door();
        let (setup, first) = serve::prepare(&folder.machine, watch.clone())?;
        if serve::is_first_start(&setup) {
            note("The first start takes some seconds longer.");
        }
        match Server::open(setup) {
            // Someone was faster.
            Err(Error::Listen { .. }) => {}
            server => return Ok((server.map_err(|error| serve::explain(&error))?, first)),
        }
    }
}

/// Tells the one who hears all news what others say, for as long as there is something.
fn hand_on(all: impl Iterator<Item = News> + Send + 'static, news: Sender<News>) {
    thread::spawn(move || {
        for it in all {
            if news.send(it).is_err() {
                return;
            }
        }
    });
}
