//! What someone typed behind a command's name. The usage that `--help` shows is also what this goes
//! by, so the two can't differ.
//!
//! A word such as `DIR` is a value that has to be there, `[AGENT]` one that may be missing, `[--json]`
//! a flag, and `[--in PLACE]` an option with a value.

use std::collections::BTreeMap;

use crate::failure::{Failure, Result};

#[derive(Debug)]
pub(crate) struct Arguments(BTreeMap<&'static str, String>);

struct Usage {
    /// Whether each has to be there, in their order.
    values: Vec<(&'static str, bool)>,
    /// Those that take a value.
    options: BTreeMap<&'static str, bool>,
}

impl Usage {
    fn read(usages: [&'static str; 2]) -> Self {
        let mut found = Self {
            values: Vec::new(),
            options: BTreeMap::new(),
        };
        let mut words = usages.into_iter().flat_map(str::split_whitespace);
        while let Some(word) = words.next() {
            let name = word.trim_matches(['[', ']']);
            if name.starts_with("--") {
                let takes_value = !word.ends_with(']');
                if takes_value {
                    words.next();
                }
                found.options.insert(name, takes_value);
            } else {
                found.values.push((name, !word.starts_with('[')));
            }
        }
        found
    }

    fn option(&self, name: &str) -> Option<(&'static str, bool)> {
        let (name, takes_value) = self.options.get_key_value(name)?;
        Some((*name, *takes_value))
    }
}

impl Arguments {
    pub(crate) fn read(
        usages: [&'static str; 2],
        words: impl IntoIterator<Item = String>,
    ) -> Result<Self, String> {
        let usage = Usage::read(usages);
        let mut found = BTreeMap::new();
        let mut values = usage.values.iter();
        let mut words = words.into_iter();
        let mut are_options_over = false;
        while let Some(word) = words.next() {
            if word == "--" && !are_options_over {
                are_options_over = true;
            } else if word.starts_with("--") && !are_options_over {
                let (name, value) = match word.split_once('=') {
                    Some((name, value)) => (name, Some(value.to_owned())),
                    None => (&*word, None),
                };
                let (name, takes_value) = usage
                    .option(name)
                    .ok_or_else(|| format!("there is no option {name}"))?;
                let value = match (takes_value, value) {
                    (true, value) => value
                        .or_else(|| words.next())
                        .ok_or_else(|| format!("{name} needs a value"))?,
                    (false, None) => String::new(),
                    (false, Some(_)) => return Err(format!("{name} takes no value")),
                };
                if found.insert(name, value).is_some() {
                    return Err(format!("{name} is there twice"));
                }
            } else {
                let (name, _) = values
                    .next()
                    .ok_or_else(|| format!("{word:?} is one word too many"))?;
                found.insert(name, word);
            }
        }
        match values.find(|(_, has_to_be)| *has_to_be) {
            Some((name, _)) => Err(format!("{name} is missing")),
            None => Ok(Self(found)),
        }
    }

    /// One that has to be there.
    pub(crate) fn value(&self, name: &str) -> &str {
        self.get(name)
            .expect("the usage has it without brackets, so it was there")
    }

    pub(crate) fn get(&self, name: &str) -> Option<&str> {
        self.0.get(name).map(|value| &**value)
    }
}

/// A command that can't be read, with where to look it up.
pub(crate) fn unreadable(command: &str, why: String) -> Failure {
    let next = format!("`colossal {command} --help` shows how it goes.");
    Failure::typing(why, next)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(words: &str) -> Result<Arguments, String> {
        let usages = ["DIR [NAME] [--machines HOST:PORT,...]", "[--json]"];
        Arguments::read(usages, words.split_whitespace().map(str::to_owned))
    }

    #[test]
    fn values_and_options_come_in_any_order() {
        for words in [
            "shop --machines a,b --json",
            "--json --machines=a,b shop",
            "--machines a,b --json -- shop",
        ] {
            let arguments = read(words).unwrap();
            assert_eq!(arguments.value("DIR"), "shop");
            assert_eq!(arguments.get("NAME"), None);
            assert_eq!(arguments.get("--machines"), Some("a,b"));
            assert!(arguments.get("--json").is_some());
        }
        let dashes = read("-- --shop").unwrap();
        assert_eq!(dashes.value("DIR"), "--shop");
    }

    #[test]
    fn what_the_usage_lacks_is_an_error() {
        for (words, why) in [
            ("", "DIR is missing"),
            ("a b c", "\"c\" is one word too many"),
            ("a --port 1", "there is no option --port"),
            ("a --machines", "--machines needs a value"),
            ("a --json=yes", "--json takes no value"),
            ("a --json --json", "--json is there twice"),
        ] {
            assert_eq!(read(words).unwrap_err(), why);
        }
    }
}
