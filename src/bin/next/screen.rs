//! Everything that is printed: words for people, or JSON for programs.
//!
//! What agents, tools and other people wrote can hold codes that move a terminal's cursor or turn a
//! line around, so nothing is printed before [`plain`] has seen it.

use std::fmt::Write as _;
use std::io::{self, IsTerminal as _, Write as _};
use std::{env, process};

use serde::Serialize;

use crate::failure::{Failure, Kind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Form {
    Text,
    Json,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Screen {
    form: Form,
    has_colours: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Colour {
    None,
    Green,
    Yellow,
    Red,
}

#[derive(Clone, Debug)]
pub(crate) struct Cell {
    text: String,
    colour: Colour,
}

impl Cell {
    pub(crate) fn new(text: impl Into<String>, colour: Colour) -> Self {
        let text = text.into();
        Self { text, colour }
    }
}

impl<T: Into<String>> From<T> for Cell {
    fn from(text: T) -> Self {
        Self::new(text, Colour::None)
    }
}

impl Screen {
    pub(crate) fn new(form: Form) -> Self {
        let has_colours = io::stdout().is_terminal() && env::var_os("NO_COLOR").is_none();
        Self { form, has_colours }
    }

    /// Prints a result, of which `text` makes words for people.
    pub(crate) fn show<T: Serialize>(self, result: &T, text: impl FnOnce(&T) -> String) {
        match self.form {
            Form::Text => print(&text(result)),
            Form::Json => print(&json(result)),
        }
    }

    /// Puts words on a terminal as they come, and says whether anyone could see them. What a script
    /// reads is only the result.
    pub(crate) fn say(self, words: &str) -> bool {
        let is_seen = self.form == Form::Text && io::stdout().is_terminal();
        if is_seen {
            print!("{}", plain(words));
            let _ = io::stdout().flush();
        }
        is_seen
    }

    pub(crate) fn fail(self, failure: &Failure) {
        let text = match self.form {
            Form::Text => format!("error: {}", plain(&failure.to_string())),
            Form::Json => {
                let error = serde_json::json!({"code": failure.code, "message": failure.what});
                json(&serde_json::json!({ "error": error }))
            }
        };
        // If nobody hears it, there is still the exit code.
        let _ = writeln!(io::stderr(), "{text}");
    }

    /// Columns under their names, each as wide as it has to be.
    pub(crate) fn table<const N: usize>(self, names: [&str; N], rows: &[[Cell; N]]) -> String {
        let names = names.map(Cell::from);
        let all = || [&names].into_iter().chain(rows);
        let mut widths = [0; N];
        for row in all() {
            for (width, cell) in widths.iter_mut().zip(row) {
                *width = plain(&cell.text).chars().count().max(*width);
            }
        }
        let mut table = String::new();
        for row in all() {
            let mut line = String::new();
            for (cell, width) in row.iter().zip(widths) {
                let text = format!("{:width$}", plain(&cell.text).replace('\n', " "));
                line += &self.paint(&text, cell.colour);
                line += "   ";
            }
            table += line.trim_end();
            table += "\n";
        }
        table.pop();
        table
    }

    fn paint(self, text: &str, colour: Colour) -> String {
        let code = match colour {
            Colour::None => return text.to_owned(),
            Colour::Green => 32,
            Colour::Yellow => 33,
            Colour::Red => 31,
        };
        if self.has_colours {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }
}

/// Ends the program if nobody reads its output any more, as others do.
pub(crate) fn print(text: &str) {
    if writeln!(io::stdout(), "{text}").is_err() {
        process::exit(Kind::Here.exit_code().into());
    }
}

fn json<T: Serialize>(result: &T) -> String {
    serde_json::to_string(result).expect("what we print has only text as names")
}

/// The text without what a terminal would obey instead of showing it. Line breaks and tabs stay.
pub(crate) fn plain(text: &str) -> String {
    let is_order = |c: char| {
        c.is_control() && c != '\n' && c != '\t'
            // These turn the direction of a line, so that it reads as something else.
            || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    text.replace(is_order, "\u{fffd}")
}

/// Bytes as people say them.
pub(crate) fn bytes(count: u64) -> String {
    let units = ["bytes", "KB", "MB", "GB", "TB"];
    let mut unit = 0;
    let (mut whole, mut rest) = (count, 0);
    while whole >= 1_000 && unit + 1 < units.len() {
        (whole, rest) = (whole / 1_000, whole % 1_000 / 100);
        unit += 1;
    }
    let mut text = whole.to_string();
    if whole < 10 && unit > 0 {
        let _ = write!(text, ".{rest}");
    }
    format!("{text} {}", units[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Screen = Screen {
        form: Form::Text,
        has_colours: true,
    };

    #[test]
    fn columns_are_as_wide_as_what_is_in_them() {
        let away = Cell::new("away", Colour::Red);
        let rows = [["1".into(), "leads".into()], ["2".into(), away]];
        assert_eq!(
            SCREEN.table(["MACHINE", "ROLE"], &rows),
            "MACHINE   ROLE\n1         leads\n2         \x1b[31maway \x1b[0m"
        );
    }

    #[test]
    fn what_agents_write_gives_a_terminal_no_orders() {
        let text = "a\x1b[2Jb\u{202e}c\nd\te\u{9b}f";
        assert_eq!(plain(text), "a\u{fffd}[2Jb\u{fffd}c\nd\te\u{fffd}f");
        let table = SCREEN.table(["NAME"], &[["x\x1b[1A\ny".into()]]);
        assert_eq!(table, "NAME\nx\u{fffd}[1A y");
    }

    #[test]
    fn bytes_are_short() {
        for (count, text) in [
            (0, "0 bytes"),
            (999, "999 bytes"),
            (1_250, "1.2 KB"),
            (64 << 20, "67 MB"),
            (2_000_000_000, "2.0 GB"),
            (u64::MAX, "18446744 TB"),
        ] {
            assert_eq!(bytes(count), text);
        }
    }
}
