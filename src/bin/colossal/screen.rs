//! Everything that is printed: words for people, or JSON for programs.
//!
//! What agents, tools and other people wrote can hold codes that move a terminal's cursor or turn a
//! line around. So nothing else in this program prints, and what is printed here is made harmless on
//! its way out. Colours aren't codes before that, but the parts of a [`Text`].

use std::fmt::Write as _;
use std::io::{self, IsTerminal, Write as _};
use std::ops::Add;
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
    /// For what matters less.
    Dim,
}

/// Words in their colours.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Text(Vec<(String, Colour)>);

impl<T: Into<String>> From<T> for Text {
    fn from(text: T) -> Self {
        Self(vec![(text.into(), Colour::None)])
    }
}

impl<T: Into<Text>> Add<T> for Text {
    type Output = Self;

    fn add(mut self, more: T) -> Self {
        self.0.extend(more.into().0);
        self
    }
}

impl Text {
    /// What a terminal may get.
    fn render(&self, has_colours: bool) -> String {
        let parts = self.0.iter().map(|(text, colour)| {
            let code = match colour {
                Colour::None => return plain(text),
                Colour::Green => 32,
                Colour::Yellow => 33,
                Colour::Red => 31,
                Colour::Dim => 2,
            };
            if has_colours {
                format!("\x1b[{code}m{}\x1b[0m", plain(text))
            } else {
                plain(text)
            }
        });
        parts.collect()
    }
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
        let has_colours = has_colours(&io::stdout());
        Self { form, has_colours }
    }

    /// Prints a result, of which `text` makes words for people.
    pub(crate) fn show<T: Serialize, W: Into<Text>>(self, result: &T, text: impl FnOnce(&T) -> W) {
        match self.form {
            Form::Text => write_out(&text(result).into().render(self.has_colours)),
            Form::Json => write_out(&json(result)),
        }
    }

    /// Puts words on a terminal as they come, and says whether anyone could see them. What a script
    /// reads is only the result.
    pub(crate) fn say(self, words: &str) -> bool {
        let is_seen = self.form == Form::Text && io::stdout().is_terminal();
        if is_seen {
            let mut out = io::stdout();
            let _ = write!(out, "{}", plain(words)).and_then(|()| out.flush());
        }
        is_seen
    }

    /// Tells people or a script something while a command waits, beside its result.
    pub(crate) fn tell<T: Serialize>(self, it: &T, text: impl FnOnce(&T) -> String) {
        match self.form {
            Form::Text => note(text(it)),
            Form::Json => note(json(it)),
        }
    }

    /// Tells people that something goes on. A script waits for the result anyway.
    pub(crate) fn mention(self, text: impl Into<Text>) {
        match self.form {
            Form::Text => note(text),
            Form::Json => {}
        }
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
    pub(crate) fn table<const N: usize>(names: [&str; N], rows: &[[Cell; N]]) -> Text {
        let names = names.map(Cell::from);
        let all = || [&names].into_iter().chain(rows);
        let mut widths = [0; N];
        for row in all() {
            for (width, cell) in widths.iter_mut().zip(row) {
                *width = cell.text.chars().count().max(*width);
            }
        }
        let mut table = Text::default();
        for (index, row) in all().enumerate() {
            if index > 0 {
                table = table + "\n";
            }
            let mut gap = 0;
            for (cell, width) in row.iter().zip(widths) {
                if !cell.text.is_empty() {
                    table = table + " ".repeat(gap);
                    table.0.push((line(&cell.text), cell.colour));
                    gap = 0;
                }
                gap += width - cell.text.chars().count() + 3;
            }
        }
        table
    }
}

/// One line of many for programs, and more may follow. Fails if nobody reads them any more.
pub(crate) fn log(line: &impl Serialize) -> io::Result<()> {
    writeln!(io::stdout(), "{}", json(line))
}

pub(crate) fn print(text: impl Into<Text>) {
    write_out(&text.into().render(false));
}

/// Tells people something that is no result.
pub(crate) fn note(text: impl Into<Text>) {
    // If nobody hears it, nothing is lost that a script needs.
    let mut out = io::stderr();
    let _ = writeln!(out, "{}", text.into().render(has_colours(&out)));
}

pub(crate) fn dim(text: impl Into<String>) -> Text {
    Text(vec![(text.into(), Colour::Dim)])
}

fn has_colours(out: &impl IsTerminal) -> bool {
    out.is_terminal() && env::var_os("NO_COLOR").is_none()
}

/// The same without an end of the line, for an answer behind it.
pub(crate) fn ask(question: &str) {
    let _ = write!(io::stderr(), "{}", plain(question));
}

/// Ends the program if nobody reads its output any more, as others do.
fn write_out(text: &str) {
    if writeln!(io::stdout(), "{text}").is_err() {
        process::exit(Kind::Here.exit_code().into());
    }
}

fn json<T: Serialize>(result: &T) -> String {
    let text = serde_json::to_string(result).expect("what we print has only text as names");
    if !text.contains(is_order) {
        return text;
    }
    // They are only within strings, where a number says the same.
    let escape = |c: char| {
        if is_order(c) {
            format!("\\u{:04x}", u32::from(c))
        } else {
            c.to_string()
        }
    };
    text.chars().map(escape).collect()
}

/// Whether a terminal would obey it instead of showing it. Line breaks and tabs are fine.
fn is_order(c: char) -> bool {
    c.is_control() && c != '\n' && c != '\t'
        // These turn the direction of a line, so that it reads as something else.
        || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn plain(text: &str) -> String {
    text.replace(is_order, "\u{fffd}")
}

/// What stays of a text on a line of its own, whoever shows it.
pub(crate) fn harmless(text: &str) -> String {
    line(&plain(text))
}

/// What someone else wrote, for the middle of a sentence. It can't begin a line of its own, which would
/// look like one of ours.
pub(crate) fn line(text: &str) -> String {
    text.replace(char::is_control, " ")
}

/// The same behind a colon, however many lines it has.
pub(crate) fn aside(text: &str) -> String {
    if text.contains('\n') {
        format!("\n{}", indent(text))
    } else {
        format!(" {}", line(text))
    }
}

/// The same for a longer text, which gets lines of its own that begin further right than ours.
pub(crate) fn indent(text: &str) -> String {
    let lines: Vec<_> = text.lines().map(|line| format!("    {line}")).collect();
    lines.join("\n")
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

    #[test]
    fn columns_are_as_wide_as_what_is_in_them() {
        let away = Cell::new("away", Colour::Red);
        let rows = [
            ["1".into(), "leads".into(), "".into()],
            ["2".into(), away, "?".into()],
        ];
        let table = Screen::table(["MACHINE", "ROLE", ""], &rows);
        assert_eq!(
            table.render(true),
            "MACHINE   ROLE\n1         leads\n2         \x1b[31maway\x1b[0m    ?"
        );
        assert!(table.render(false).ends_with("\n2         away    ?"));
    }

    #[test]
    fn what_agents_write_gives_a_terminal_no_orders() {
        let text = "a\x1b[2Jb\u{202e}c\nd\te\u{9b}f";
        let harmless = "a\u{fffd}[2Jb\u{fffd}c\nd\te\u{fffd}f";
        assert_eq!(Text::from(text).render(true), harmless);
        let red = Text(vec![(text.into(), Colour::Red)]);
        assert_eq!(red.render(true), format!("\x1b[31m{harmless}\x1b[0m"));
        let table = Screen::table(["NAME"], &[["x\x1b[1A\ny".into()]]);
        assert_eq!(table.render(false), "NAME\nx [1A y");
        let json = json(&text);
        assert!(!json.contains(is_order), "{json}");
        assert_eq!(serde_json::from_str::<String>(&json).unwrap(), text);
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
