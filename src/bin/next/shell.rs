//! Commands of ours that we suggest, for someone to copy into a shell. A name can be any text, and
//! whoever chose it may not be the one who copies.

use crate::arguments::Arguments;

/// A command, which ends where the name of something belongs, with that name, its place and the
/// cluster of the command that was given. None if a shell couldn't take it.
pub(crate) fn suggest(
    arguments: &Arguments,
    command: &str,
    name: &str,
    place: Option<&str>,
) -> Option<String> {
    // A terminal wouldn't show these as they are.
    if [Some(name), place]
        .into_iter()
        .flatten()
        .any(|it| it != crate::screen::harmless(it))
    {
        return None;
    }
    let mut words = vec![format!("colossal {command}")];
    let place = place.filter(|place| !place.is_empty());
    let cluster = arguments.get("--cluster");
    let options = [("--in", place), ("--cluster", cluster)];
    let mut more = Vec::new();
    for (option, value) in options {
        if let Some(value) = value {
            more.extend([option.to_owned(), value.to_owned()]);
        }
    }
    let name = name.to_owned();
    let is_value = command
        .rsplit(' ')
        .next()
        .is_some_and(|last| last.starts_with("--"));
    if name.starts_with('-') && !is_value {
        words.extend(more);
        words.extend(["--".to_owned(), name]);
    } else {
        words.push(name);
        words.extend(more);
    }
    Some(words.join(" "))
}
