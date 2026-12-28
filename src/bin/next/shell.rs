//! Commands of ours that we suggest, for someone to copy into a shell. A name can be any text, and
//! whoever chose it may not be the one who copies.

use crate::arguments::Arguments;

/// A command, which ends where the name of something belongs, with that name, its place and the
/// cluster of the command that was given. None if a shell couldn't take the name as it is shown.
pub(crate) fn suggest(
    arguments: &Arguments,
    command: &str,
    name: &str,
    place: Option<&str>,
) -> Option<String> {
    let mut words = vec![format!("colossal {command}")];
    let more = options(arguments, place)?;
    let name = quote(name)?;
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

/// A command about a whole place.
pub(crate) fn suggest_in(
    arguments: &Arguments,
    command: &str,
    place: Option<&str>,
) -> Option<String> {
    let mut words = vec![format!("colossal {command}")];
    words.extend(options(arguments, place)?);
    Some(words.join(" "))
}

/// The place, and the cluster of the command that was given.
fn options(arguments: &Arguments, place: Option<&str>) -> Option<Vec<String>> {
    let place = place.filter(|place| !place.is_empty());
    let cluster = arguments.get("--cluster");
    let mut words = Vec::new();
    for (option, value) in [("--in", place), ("--cluster", cluster)] {
        if let Some(value) = value {
            words.extend([option.to_owned(), quote(value)?]);
        }
    }
    Some(words)
}

/// One word for a shell, whatever is in it.
pub(crate) fn quote(word: &str) -> Option<String> {
    if word != crate::screen::harmless(word) {
        return None;
    }
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "-_./:@%+,".contains(c);
    if !word.is_empty() && word.chars().all(is_plain) {
        return Some(word.to_owned());
    }
    Some(format!("'{}'", word.replace('\'', r"'\''")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(words: &str) -> Arguments {
        let words = words.split_whitespace().map(str::to_owned);
        Arguments::read(["[--cluster NAME]", ""], words).unwrap()
    }

    #[test]
    fn a_name_is_one_word_and_nothing_else_to_a_shell() {
        let suggest = |name| suggest(&arguments(""), "resume", name, None);
        for (name, words) in [
            ("anna", "anna"),
            ("anna-2@eu.example", "anna-2@eu.example"),
            ("x; rm -rf ~", "'x; rm -rf ~'"),
            ("$(id)", "'$(id)'"),
            ("it's", r"'it'\''s'"),
            ("Zoë", "'Zoë'"),
            ("~", "'~'"),
            ("", "''"),
            ("-x", "-- -x"),
            ("--in", "-- --in"),
        ] {
            assert_eq!(suggest(name).unwrap(), format!("colossal resume {words}"));
        }
        for name in ["a\nb", "a\tb", "a\x1b[2K", "a\u{202e}b", "a\u{7f}"] {
            assert_eq!(suggest(name), None);
        }
    }

    #[test]
    fn a_command_goes_to_the_same_place_and_cluster() {
        let arguments = arguments("--cluster shop");
        let suggest = |name, place| suggest(&arguments, "why", name, place).unwrap();
        assert_eq!(
            suggest("anna", Some("")),
            "colossal why anna --cluster shop"
        );
        assert_eq!(
            suggest("anna", Some("a/~b")),
            "colossal why anna --in 'a/~b' --cluster shop"
        );
        assert_eq!(
            suggest("-a", Some("eu")),
            "colossal why --in eu --cluster shop -- -a"
        );
        // What stands behind an option is never read as one.
        let send = super::suggest(&arguments, "send AGENT TEXT --program", "-a", None);
        let right = "colossal send AGENT TEXT --program -a --cluster shop";
        assert_eq!(send.unwrap(), right);
    }
}
