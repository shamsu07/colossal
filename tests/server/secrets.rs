//! Keys that people put there for their tools.

use std::fs;
use std::io::Write as _;
use std::path::Path;

use colossal_core::{BoundaryChange, BoundaryId, Command, Name, Tool, ToolKey};
use colossal_gateway::testing::{Provider, Then, response};

use super::agents::put_program;
use super::machines::{Child, Machines};
use super::people::{People, ask_one};
use super::provider::{
    ANSWER, ONCE, OTHER, REFUSED, address, begin, ends, put_tool, tool, writes_down,
};
use super::wire::{Outcome, Wish};
use super::{Needs, Test};

pub(crate) const TESTS: &[Test] = &[(
    "a_key_goes_to_its_provider_and_into_no_file",
    Needs::Nothing,
    a_key_goes_to_its_provider_and_into_no_file,
)];

const KEY: &str = "model";
const FIRST: &str = "the-first-key-of-a-provider";
const SECOND: &str = "the-second-key-of-a-provider";

fn change_keys(machines: &mut Machines, people: &mut People, change: BoundaryChange) {
    let id = BoundaryId::OUTERMOST;
    people.ask(machines, Command::Boundary { id, change });
    people.wait(machines);
}

fn put_key(machines: &mut Machines, people: &mut People, machine: u16, key: &str) {
    let name = || Name::from(KEY);
    let sealed = ask_one(machines, machine, || Wish::Seal {
        name: name(),
        key: key.to_owned().try_into().unwrap(),
    });
    let Outcome::Sealed(sealed) = sealed else {
        panic!("{sealed:?}");
    };
    let put = BoundaryChange::PutToolKey {
        name: name(),
        sealed,
    };
    change_keys(machines, people, put);
}

/// The files below this directory that hold any of these words.
fn files_with(directory: &Path, words: &[&str]) -> Vec<String> {
    let mut found = Vec::new();
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files_with(&path, words));
            continue;
        }
        let bytes = fs::read(&path).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        if words.iter().any(|word| text.contains(word)) {
            found.push(path.display().to_string());
        }
    }
    found
}

/// The provider sends the key back, which somebody may do who wants to have it saved.
fn a_key_goes_to_its_provider_and_into_no_file() {
    let provider = Provider::new(|request, stream| {
        let answer = format!("{request} {ANSWER}");
        let _ = stream.write_all(response(200, "", &answer).as_bytes());
        Then::Keep
    });
    let mut machines = Machines::start(3);
    let mut people = People::new(&mut machines, 1);
    // Both go with the same key, but one of them asks for it in the wrong header.
    for (name, header) in [(ONCE, "authorization"), (OTHER, "x-key")] {
        let key = ToolKey {
            name: KEY.into(),
            header: header.into(),
        };
        let tool = Tool {
            key: Some(key),
            ..tool(&provider, name)
        };
        put_tool(&mut machines, &mut people, name, tool);
        let call = format!(
            r#"{{"call":{{"tag":1,"method":"GET","url":"{}/$$$$$$","headers":[["authorization","Bearer tool:{name}"]]}}}}"#,
            address(&provider, name)
        );
        put_program(&mut machines, &mut people, name, &writes_down(&call));
    }
    let mut agents = Vec::new();
    let mut call = |machines: &mut Machines, people: &mut People, name| {
        begin(machines, people, &mut agents, name);
        ends(machines, people, &agents).pop().unwrap()
    };

    assert_eq!(call(&mut machines, &mut people, ONCE), REFUSED);
    put_key(&mut machines, &mut people, 1, FIRST);
    assert_eq!(call(&mut machines, &mut people, ONCE), ANSWER);
    assert_eq!(call(&mut machines, &mut people, OTHER), ANSWER);
    // Whichever machine leads opens what another has sealed.
    let leads = |id: &u16| machines.has_child(*id, Child::Gateway);
    let leader = machines.all().find(leads).unwrap();
    machines.kill(leader);
    people.has_happened();
    let other = machines.awake()[0];
    put_key(&mut machines, &mut people, other, SECOND);
    machines.begin(leader);
    assert_eq!(call(&mut machines, &mut people, ONCE), ANSWER);
    let gone = BoundaryChange::RemoveToolKey(KEY.into());
    change_keys(&mut machines, &mut people, gone);
    assert_eq!(call(&mut machines, &mut people, ONCE), REFUSED);

    let heard = provider.heard();
    let keys = heard.iter().map(|(_, request)| {
        let mut lines = request.lines();
        let line = lines.find_map(|line| line.strip_prefix("authorization: Bearer "));
        line.unwrap().to_owned()
    });
    assert_eq!(keys.collect::<Vec<_>>(), [FIRST, "tool:other", SECOND]);
    for id in machines.all() {
        let found = files_with(&machines.data(id), &[FIRST, SECOND]);
        assert!(found.is_empty(), "{found:?}");
        // They do hold what came back.
        assert!(!files_with(&machines.data(id), &["Bearer tool:once"]).is_empty());
    }
}
