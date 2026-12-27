//! What a person is asked at a terminal. A script is never asked, since nobody would answer.

use std::io::{self, BufRead as _, IsTerminal as _, Write as _};

use rustix::termios::{LocalModes, OptionalActions, tcgetattr, tcsetattr};

use crate::arguments::Arguments;
use crate::failure::{Failure, Result, UNCHANGED};
use crate::screen::plain;

/// Whether someone can read a question and answer it.
pub(crate) fn is_someone_there() -> bool {
    io::stdin().is_terminal() && io::stderr().is_terminal()
}

/// Goes on only if a person says yes, or `--yes` said it before.
pub(crate) fn confirm(arguments: &Arguments, question: &str) -> Result<()> {
    if arguments.get("--yes").is_some() {
        return Ok(());
    }
    if !is_someone_there() {
        let next = "Add `--yes` if it is what you want.";
        return Err(Failure::typing("this has to be confirmed", next));
    }
    let answer = line(&format!("{question} [y/N] "))?;
    if ["y", "yes"].contains(&answer.to_lowercase().as_str()) {
        Ok(())
    } else {
        Err(Failure::here("you didn't say yes", UNCHANGED))
    }
}

pub(crate) fn line(question: &str) -> Result<String> {
    eprint!("{}", plain(question));
    let _ = io::stderr().flush();
    let mut line = String::new();
    let count = io::stdin().lock().read_line(&mut line);
    match count {
        Ok(1..) => Ok(line.trim().to_owned()),
        Ok(0) => Err(Failure::here("there was no answer", UNCHANGED)),
        Err(error) => {
            let what = format!("the answer can't be read: {error}");
            Err(Failure::here(what, UNCHANGED))
        }
    }
}

/// The same for what nobody may read over a shoulder.
pub(crate) fn secret(question: &str) -> Result<String> {
    let terminal = io::stdin();
    let unhidden = |error| {
        let what = format!("the terminal shows what is typed: {error}");
        Failure::here(what, "Set it in the environment instead.")
    };
    let before = tcgetattr(&terminal).map_err(unhidden)?;
    let mut hidden = before.clone();
    hidden.local_modes.remove(LocalModes::ECHO);
    tcsetattr(&terminal, OptionalActions::Now, &hidden).map_err(unhidden)?;
    let answer = line(question);
    let _ = tcsetattr(&terminal, OptionalActions::Now, &before);
    eprintln!();
    answer
}
