//! `colossal replay` on machines that have run, and on directories that it can't do anything with.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::thread;
use std::time::Duration;

use colossal_core::{Effect, Entry, NewCall, Record, Step, StepResult};
use colossal_log::{Journal, Write};
use colossal_node::go_through;
use colossal_store::{OwnerCount, encode_record};
use raft::eraftpb;
use rustix::process::{Pid, Signal, kill_process};
use serde_json::Value;

use crate::home::{Home, Outcome};
use crate::providers::Providers;
use crate::script;

/// The program of the other tests, whose agents also nap for a moment if they are told to.
fn napping(providers: &Providers) -> String {
    let nap = r#"{"status":"open","effects":[{"timer":{"tag":"rest","at":0}}]}"#;
    let end = r#"{"status":"done","result":"rested","effects":[]}"#;
    let program = script::program(providers);
    let rules = program.strip_prefix('=').unwrap();
    format!("=\"message\":{{\t\"body\":\"nap\t{nap}\n\"timer\":{{\t\"tag\":\"\t{end}\n{rules}")
}

/// Another version of what this shop's agents run.
fn deploy(home: &Home, program: &str) {
    fs::write(home.path("assistant.js"), program).unwrap();
    home.run("deploy assistant.js").good();
}

fn stop(home: &mut Home) {
    home.signal("shop", Signal::INT);
    assert_eq!(home.see_off("shop"), Some(0));
}

/// All files in here, wherever they are.
fn files(directory: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut found = BTreeMap::new();
    for file in fs::read_dir(directory).unwrap() {
        let file = file.unwrap();
        if file.path().is_dir() {
            found.extend(files(&file.path()));
        } else {
            let name = file.path().to_str().unwrap().to_owned();
            found.insert(name, fs::read(file.path()).unwrap());
        }
    }
    found
}

/// Lets agents do all that they can, and stops the machine.
fn busy_shop(providers: &Providers) -> Home {
    let mut home = Home::with_shop(providers);
    deploy(&home, &napping(providers));
    for text in ["hello", "keep color red", "nap", "throw", "make ben"] {
        let send = format!("send anna \"{text}\" --program assistant --wait 0");
        home.run(&send).good();
    }
    home.run_until("agent anna", "idle");
    home.run("send carl think --program assistant --wait 0")
        .good();
    let call = providers.next_call();
    home.kill("shop");
    drop(call);
    home.serve("shop");
    // It goes out again.
    providers.next_call().answer("a thought");
    home.run_until("agent carl", "idle");
    deploy(&home, &(napping(providers) + "\n"));
    home.run("send carl nap").good();
    stop(&mut home);
    home
}

#[test]
fn all_that_agents_did_comes_to_the_same_again() {
    let providers = Providers::new();
    let home = busy_shop(&providers);
    let before = files(&home.path("shop"));
    let all = home.run("replay shop --json");
    assert_eq!(all.error, "");
    let all = all.json();
    assert_eq!(
        (&all["different"], &all["shown"]),
        (&0.into(), &Value::Array(vec![]))
    );
    assert_eq!(
        (&all["missing"], &all["unchecked"]),
        (&Value::Null, &Value::Array(vec![]))
    );
    // Anna took 6 steps, her helper 1 and Carl 4.
    assert_eq!(all["same"], 11, "{all}");
    let carl = home.run("replay shop carl --json").json();
    assert_eq!(
        (&carl["same"], &carl["records"]),
        (&4.into(), &all["records"])
    );
    let words = home.run("replay shop carl");
    // The log has an entry without a record for each of the two starts.
    let last = all["records"].as_u64().unwrap() + 2;
    assert_eq!(words.error, format!("At record 2 of {last}.\n"));
    let words = words.good();
    assert!(
        words.starts_with("4 steps came to the same as before"),
        "{words}"
    );
    let nobody = home.run("replay shop dora").bad(5);
    assert!(nobody.contains("no agent called dora"), "{nobody}");
    // No call went out, and nothing was written.
    assert!(providers.call_within(Duration::ZERO).is_none());
    assert_eq!(files(&home.path("shop")), before);
}

#[test]
fn a_replay_leaves_nothing_behind_even_if_someone_stops_it() {
    let providers = Providers::new();
    let home = busy_shop(&providers);
    let folder = home.path("temporary");
    fs::create_dir(&folder).unwrap();
    let is_empty = || fs::read_dir(&folder).unwrap().next().is_none();
    let mut command = home.colossal(&["replay", "shop"]);
    command.env("TMPDIR", &folder);
    Outcome::of(&mut command).good();
    assert!(is_empty());

    let mut replay = command.stderr(Stdio::piped()).spawn().unwrap();
    while is_empty() && replay.try_wait().unwrap().is_none() {
        thread::yield_now();
    }
    kill_process(Pid::from_child(&replay), Signal::INT).unwrap();
    let end = replay.wait_with_output().unwrap();
    let error = String::from_utf8(end.stderr).unwrap();
    assert!(error.contains("stopped before the end"), "{error}");
    assert_eq!(end.status.code(), Some(1));
    assert!(is_empty());
}

/// Writes the machine's log anew, with these changes to its steps.
fn tamper(home: &Home, mut change: impl FnMut(&mut Step)) {
    let data = home.path("shop/data");
    let scratch = tempfile::tempdir().unwrap();
    let mut entries = Vec::new();
    go_through(&data, scratch.path(), |rows, entry| {
        let Entry {
            number,
            time,
            mut record,
        } = entry.clone();
        if let Record::Step(step) = &mut record {
            change(step);
        }
        let mut bytes = Vec::new();
        encode_record(rows, (OwnerCount(1), time), &record, &mut bytes).unwrap();
        entries.push((number.0, bytes));
        Ok(())
    })
    .unwrap();
    let (last, bytes) = entries.last().unwrap().clone();
    entries.push((last + 1, bytes));
    write_log(&data, entries);
}

/// Those that are left out hold no record.
fn write_log(data: &Path, records: Vec<(u64, Vec<u8>)>) {
    let path = data.join("journal");
    fs::remove_file(&path).unwrap();
    let mut records: BTreeMap<_, _> = records.into_iter().collect();
    let last = *records.keys().next_back().unwrap();
    let entries = (1..=last).map(|index| eraftpb::Entry {
        term: 1,
        index,
        data: records.remove(&index).unwrap_or_default(),
        ..Default::default()
    });
    let (mut journal, _) = Journal::open_node(&path, 1, 0, &[1]).unwrap();
    journal
        .write(0, vec![Write::Entries(entries.collect())])
        .unwrap();
    journal.sync().unwrap();
}

#[test]
fn a_step_that_the_log_has_otherwise_is_named() {
    let providers = Providers::new();
    let home = busy_shop(&providers);
    // As it is, but in a log of its own, where someone saves the last step again.
    tamper(&home, |_| {});
    let all = home.run("replay shop --json").json();
    assert_eq!(all["same"], 11);
    let unchecked = &all["unchecked"][0];
    assert_eq!(
        (&unchecked["code"], &unchecked["steps"]),
        (&"refused".into(), &1.into())
    );

    let mut changed = None;
    tamper(&home, |step| {
        if let StepResult::Open(effects) = &mut step.result
            && let Some(Effect::Call(NewCall { content, .. })) = effects.first_mut()
        {
            let place = content
                .windows(8)
                .position(|it| it == b"table\": ")
                .unwrap();
            content[place + 8] = b'5';
            changed = Some((step.turn.0, step.step.0));
        }
    });
    let (turn, step) = changed.unwrap();
    let failed = home.run("replay shop --json");
    assert_eq!(failed.code, 1, "{failed:?}");
    let found: Value = serde_json::from_str(&failed.out).unwrap();
    assert_eq!(
        (&found["same"], &found["different"]),
        (&10.into(), &1.into())
    );
    let shown = &found["shown"][0];
    assert_eq!(
        (&shown["agent"], &shown["program"]),
        (&"carl".into(), &"assistant".into())
    );
    assert_eq!(
        (&shown["turn"], &shown["step"]),
        (&turn.into(), &step.into())
    );
    let ends = ["then", "now"].map(|key| shown[key].as_str().unwrap());
    assert!(
        ends[0].contains("table\": 5") && ends[1].contains("table\": 4"),
        "{shown}"
    );
    let words = home.run("replay shop").out;
    assert!(
        words.contains("carl, turn 1, step 1, with version "),
        "{words}"
    );
    // Anna's are as they were.
    home.run("replay shop anna").good();
}

#[test]
fn a_step_whose_hash_was_changed_is_named_and_so_is_the_one_that_builds_on_it() {
    let providers = Providers::new();
    let home = busy_shop(&providers);
    tamper(&home, |step| {
        if let StepResult::Open(effects) = &step.result
            && let Some(Effect::Call(_)) = effects.first()
        {
            step.digest.0[0] ^= 1;
        }
    });
    let failed = home.run("replay shop --json");
    assert_eq!(failed.code, 1, "{failed:?}");
    let found: Value = serde_json::from_str(&failed.out).unwrap();
    let shown = found["shown"].as_array().unwrap();
    let named: Vec<_> = shown
        .iter()
        .map(|it| (&it["agent"], &it["turn"], &it["step"]))
        .collect();
    let carl = "carl".into();
    assert_eq!(
        named,
        [(&carl, &1.into(), &1.into()), (&carl, &1.into(), &2.into())]
    );
}

#[test]
fn what_has_no_whole_history_is_refused() {
    let providers = Providers::new();
    let mut home = Home::with_shop(&providers);
    home.run("send anna hello --program assistant").good();
    let refused = home.run("replay shop").bad(1);
    assert!(refused.contains("Stop it first"), "{refused}");
    stop(&mut home);

    home.run("backup shop copy").good();
    let refused = home.run("replay copy").bad(1);
    assert!(
        refused.contains("copy is a backup, which has no history"),
        "{refused}"
    );

    // The others gave it a copy of the state in the place of what it had missed.
    let path = home.path("shop/data/journal");
    let (mut journal, groups) = Journal::open_node(&path, 1, 0, &[1]).unwrap();
    let entries = &groups[&0].entries;
    let place = |index| eraftpb::SnapshotMetadata {
        index,
        term: 1,
        ..Default::default()
    };
    let half = entries.len() / 2;
    journal.archive(0).append(&entries[..half]).unwrap();
    let half = Write::Compact(place(entries[half - 1].index));
    let copy = Write::Install(place(entries.last().unwrap().index + 10));
    journal.write(0, vec![half, copy]).unwrap();
    journal.sync().unwrap();
    drop(journal);
    let part = home.run("replay shop --json");
    let missing = part.error;
    let found: Value = serde_json::from_str(&part.out).unwrap();
    let words = format!("record {} is missing", found["missing"]);
    assert!(part.code == 1 && missing.contains(&words), "{missing}");

    fs::remove_dir_all(path.with_extension("archive")).unwrap();
    let refused = home.run("replay shop").bad(1);
    assert!(
        refused.contains("the beginning of this machine's history is gone"),
        "{refused}"
    );

    home.run("init empty").good();
    let refused = home.run("replay empty").bad(1);
    assert!(refused.contains("has never run"), "{refused}");
}
