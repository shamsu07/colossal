//! What the agents of these tests do, as rules of the engine that is made up. Those in `tests/commands`
//! do the same.

use std::fmt::Write as _;

use super::providers::Providers;

/// Later than any test waits.
const LATE: u64 = 9_999_999_999_999;

/// A program whose agents do this with a message:
///
/// - `ask QUESTION` asks a person and replies with their answer
/// - `think` calls a model, and `book` a tool that may be called only once
/// - `sleep` waits for a long time
/// - `keep NAME VALUE` keeps a value, and adds it to the list `kept`
/// - `make NAME` makes a helper
/// - `throw` fails, `break` breaks a rule, and `crash` ends its worker
///
/// What the messages of `docs/http.md` ask for they do too, and they repeat anything else.
pub(crate) fn program(providers: &Providers) -> String {
    let call = |address: &str| {
        let call = format!(
            r#"{{"call":{{"tag":"it","method":"POST","url":"{address}","headers":[["content-type","application/json"]],"body":"{{\"table\": 4}}"}}}}"#
        );
        open(&call)
    };
    let think = call(&providers.model());
    let book = call(&format!("{}book", providers.bookings()));
    let ask = |question: &str| {
        open(&format!(
            r#"{{"ask":{{"tag":"it","question":"{question}","room":1000,"deadline":{LATE}}}}}"#
        ))
    };
    let keep = |name: &str, value: &str| {
        let set = format!(r#"{{"set":{{"name":"{name}","value":"{value}"}}}}"#);
        let append = format!(r#"{{"append":{{"name":"kept","items":["{value}"]}}}}"#);
        done(&format!("{set},{append}"), "I will.")
    };
    let sleep = open(&format!(r#"{{"timer":{{"tag":"nap","at":{LATE}}}}}"#));
    let make = r#"{"make":{"name":"$","message":"hello"}}"#;
    let long = "n".repeat(colossal_core::limits::NAME + 1);
    let delete = format!(r#"{{"delete":{{"name":"{long}"}}}}"#);
    let throw = r#"{"status":"failed","reason":"TypeError: x is undefined","effects":[]}"#;

    let ends = [
        (r#""call":{"#, ": reply ", done("", "$")),
        (r#""call":{"#, r#""body":""#, done("", "$")),
        (r#""call":{"#, r#""code":""#, done("", "it ended: $")),
        (r#""ask":{"#, r#""body":""#, done("", "$")),
    ];
    let messages = [
        ("ask ", ask("$")),
        ("think", think.clone()),
        ("book", book.clone()),
        ("sleep", sleep),
        ("keep ", keep("^", "|")),
        ("make ", done(make, "made")),
        ("throw", throw.to_owned()),
        ("break", done(&delete, "")),
        ("crash", "~".to_owned()),
        ("Where is order 1077", done("", "It left on Monday.")),
        ("Order more paper", ask("How many boxes?")),
        ("Remember that the color is green", keep("color", "green")),
        ("Summarize the week", think),
        ("Book the usual table", book),
        ("", done("", "you said: $")),
    ];
    let mut rules = String::from("=");
    for (first, second, outcome) in ends {
        writeln!(rules, "{first}\t{second}\t{outcome}").unwrap();
    }
    for (start, outcome) in messages {
        writeln!(rules, "\"message\":{{\t\"body\":\"{start}\t{outcome}").unwrap();
    }
    rules
}

fn open(effect: &str) -> String {
    format!(r#"{{"status":"open","effects":[{effect}]}}"#)
}

fn done(effects: &str, reply: &str) -> String {
    format!(r#"{{"status":"done","result":"{reply}","effects":[{effects}]}}"#)
}
