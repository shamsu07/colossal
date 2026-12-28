//! What stands still because a boundary is paused. People learn that where they look first, with the
//! command that lets it go on.

use colossal_door::view::{Boundary, Paused};
use colossal_door::{Part, Path};
use serde::Serialize;

use crate::arguments::Arguments;
use crate::client::{Address, Client};
use crate::failure::Result;
use crate::screen::line;
use crate::shell::suggest_in;

/// What a command shows, and what is paused around it.
#[derive(Serialize)]
pub(crate) struct Seen<T> {
    #[serde(flatten)]
    pub(crate) it: T,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) paused: Option<Paused>,
}

/// What has to go on before anything in this place does. The place may be an agent, too.
pub(crate) fn find(client: &Client, place: Option<&str>) -> Result<Option<Paused>> {
    // Whoever asks for a place with a wrong name hears it from the cluster.
    let boundary = place.map(|place| nearest(place).unwrap_or_else(|| place.to_owned()));
    let address = Address::new(["boundary"]).inside(boundary.as_deref());
    Ok(client.get::<Boundary>(&address)?.paused)
}

/// The boundary that this place is, or the first one around it.
fn nearest(place: &str) -> Option<String> {
    let mut path: Path = place.parse().ok()?;
    while let Some(Part::Agent(_)) = path.0.last() {
        path.0.pop();
    }
    Some(path.to_string())
}

pub(crate) fn describe(arguments: &Arguments, Paused { place }: &Paused) -> String {
    let what = match &**place {
        ".." => {
            return "Everything here is paused, from further out. It goes on when someone there \
                    resumes it."
                .to_owned();
        }
        "" => "Everything is paused".to_owned(),
        place => format!("Everything in {} is paused", line(place)),
    };
    match suggest_in(arguments, "resume", Some(place)) {
        Some(command) => format!("{what}. This lets it go on:\n  {command}"),
        None => format!("{what}, until someone resumes it."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pause_is_said_with_the_command_that_ends_it() {
        let arguments = |words: &str| {
            let words = words.split_whitespace().map(str::to_owned);
            Arguments::read(["[--cluster NAME]", ""], words).unwrap()
        };
        let said = |place: &str, words| {
            let place = place.to_owned();
            describe(&arguments(words), &Paused { place })
        };
        assert!(said("", "").ends_with("go on:\n  colossal resume"));
        let inner = said("support/eu", "--cluster shop");
        assert!(inner.starts_with("Everything in support/eu is paused."));
        assert!(inner.ends_with("\n  colossal resume --in support/eu --cluster shop"));
        assert!(!said("..", "").contains("colossal"));
        assert!(!said("a\u{7}b", "").contains('\u{7}'));
    }

    #[test]
    fn helpers_stand_still_with_the_boundary_around_their_agent() {
        for (place, boundary) in [
            ("support/eu", "support/eu"),
            ("support/@anna/@helper", "support"),
            ("@anna", ""),
            ("@anna/yard", "@anna/yard"),
        ] {
            assert_eq!(nearest(place).as_deref(), Some(boundary));
        }
    }
}
