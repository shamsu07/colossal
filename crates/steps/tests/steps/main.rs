//! Steps on real workers, with an engine that is made up. This program plays the workers too, when
//! a pool starts it with a worker's memory as a number. Otherwise it runs the tests.

#![expect(clippy::unwrap_used, reason = "tests may unwrap")]

use std::os::unix::fs::MetadataExt;
use std::{env, fs};

use colossal_core::testing::State;
use colossal_core::{
    AgentChange, AgentRef, Body, Command, Digest, Event, Key, Message, Part, Row, Run, StepResult,
    helper_id,
};
use colossal_node::Ran;
use colossal_steps::Fault;
use colossal_steps::testing::HOME;
use site::Site;

mod site;

/// Writes down that it ran.
const MARK: &str = r#"{"status":"done","effects":[{"set":{"name":"ran","value":true}}]}"#;
/// A program's start in these tests takes this much.
const START: u64 = 2 << 16;

fn main() {
    let is_worker = env::args()
        .nth(1)
        .is_some_and(|it| it.parse::<u64>().is_ok());
    if is_worker {
        // The pool sees the process end.
        let _ = colossal_worker::serve();
        return;
    }
    let tests: [(&str, fn()); 11] = [
        (
            "a_step_writes_to_the_helper_that_it_makes",
            a_step_writes_to_the_helper_that_it_makes,
        ),
        ("a_step_becomes_a_record", a_step_becomes_a_record),
        (
            "a_program_that_does_not_load_says_why",
            a_program_that_does_not_load_says_why,
        ),
        (
            "a_start_is_made_once_on_a_machine",
            a_start_is_made_once_on_a_machine,
        ),
        (
            "a_start_that_is_lost_or_damaged_is_made_again",
            a_start_that_is_lost_or_damaged_is_made_again,
        ),
        (
            "a_program_that_begins_otherwise_than_it_did_is_not_run",
            a_program_that_begins_otherwise_than_it_did_is_not_run,
        ),
        (
            "a_job_that_waits_for_its_start_holds_up_no_other",
            a_job_that_waits_for_its_start_holds_up_no_other,
        ),
        (
            "the_starts_that_were_used_least_go",
            the_starts_that_were_used_least_go,
        ),
        (
            "a_program_reads_the_state_as_the_turn_found_it",
            a_program_reads_the_state_as_the_turn_found_it,
        ),
        (
            "a_step_that_breaks_its_worker_says_so",
            a_step_that_breaks_its_worker_says_so,
        ),
        (
            "nothing_comes_of_what_nobody_wants",
            nothing_comes_of_what_nobody_wants,
        ),
    ];
    for (name, test) in tests {
        test();
        println!("test {name} ... ok");
    }
}

fn row(state: &State, agent: AgentRef, part: Part) -> Option<&Row> {
    state.get(&Key::Agent(agent, part))
}

fn a_step_becomes_a_record() {
    let mut site = Site::new();
    let code = site.add(MARK);
    let (agent, run) = site.agent(1, code);
    let done = site.run(&run);
    assert_eq!((done.log.agent, done.log.code), (agent, code));
    assert_eq!(done.log.trouble, None);
    site.save(&run, done.ran);
    let value = row(&site.world.state, agent, Part::Value("ran".into()));
    assert_eq!(value, Some(&Row::Bytes(b"true".to_vec())));
}

fn a_step_writes_to_the_helper_that_it_makes() {
    let mut site = Site::new();
    let code = site.add(
        r#"{"status":"done","effects":[{"make":{"name":"h","message":"go"}},
            {"send":{"to":"h","message":"and then"}},{"send":{"to":"none","message":0}}]}"#,
    );
    let (agent, run) = site.agent(1, code);
    let ran = site.run(&run).ran;
    site.save(&run, ran);
    let state = &site.world.state;
    let helper = helper_id(state, agent, &"h".into()).unwrap();
    let texts = state.iter().filter_map(|(key, row)| match (key, row) {
        (Key::Agent(to, Part::Inbox(_) | Part::Late(_) | Part::Event(..)), Row::Queued(queued)) => {
            Some((to.id, &queued.event))
        }
        _ => None,
    });
    let events: Vec<_> = texts.collect();
    let is_text = |event: &Event, right: &[u8]| {
        matches!(
            event,
            Event::Message(Message { body: Body::Text(text), .. }) if text == right
        )
    };
    let to_helper = events.iter().filter(|(to, _)| *to == helper);
    let to_helper: Vec<_> = to_helper.map(|(_, event)| *event).collect();
    let [first, second] = to_helper[..] else {
        panic!("{events:?}");
    };
    assert!(is_text(first, br#""go""#) && is_text(second, br#""and then""#));
    let returned =
        |(to, event): &(_, &Event)| *to == agent.id && matches!(event, Event::Returned { .. });
    assert_eq!(events.iter().filter(|event| returned(event)).count(), 1);
}

fn a_program_that_does_not_load_says_why() {
    let mut site = Site::new();
    match site.prepare("!line 3: not fine") {
        Err(Fault::Program(why)) => assert_eq!(why, "!line 3: not fine"),
        other => panic!("{other:?}"),
    }
    assert!(site.files().is_empty());
}

fn inode(site: &Site) -> u64 {
    fs::metadata(&site.files()[0]).unwrap().ino()
}

fn a_start_is_made_once_on_a_machine() {
    let mut site = Site::new();
    let code = site.add(MARK);
    let made = inode(&site);
    for id in 1..3 {
        site.restart();
        let (_, run) = site.agent(id, code);
        assert!(matches!(site.run(&run).ran, Ran::Step { .. }));
        assert_eq!(site.files().len(), 1);
        assert_eq!(inode(&site), made);
    }
}

fn a_start_that_is_lost_or_damaged_is_made_again() {
    let mut site = Site::new();
    let code = site.add(MARK);
    let file = site.files().remove(0);
    let good = fs::read(&file).unwrap();
    let mut other = good.clone();
    other[5_000] ^= 1;
    let damages: [Option<&[u8]>; 4] = [None, Some(b""), Some(&good[..1 << 16]), Some(&other)];
    for (id, damage) in (1..).zip(damages) {
        fs::remove_file(&file).unwrap();
        if let Some(bytes) = damage {
            fs::write(&file, bytes).unwrap();
        }
        // As if a process had ended while it wrote.
        fs::write(file.with_extension("9.new"), b"half").unwrap();
        site.restart();
        let (_, run) = site.agent(id, code);
        assert!(matches!(site.run(&run).ran, Ran::Step { .. }));
        assert_eq!(site.files(), [&*file]);
        assert_eq!(fs::read(&file).unwrap(), good);
    }
}

fn a_program_that_begins_otherwise_than_it_did_is_not_run() {
    let mut site = Site::new();
    let code = site.world.add_program(Digest([9; 32]), MARK);
    let (_, run) = site.agent(1, code);
    let done = site.run(&run);
    assert_eq!(done.ran, Ran::NotRun);
    assert_eq!(done.log.trouble, Some(Fault::OtherStart.to_string()));
    assert!(site.files().is_empty());
}

fn a_job_that_waits_for_its_start_holds_up_no_other() {
    let mut site = Site::new();
    let quick = site.add(MARK);
    let slow = site.add(r#"{"status":"done","effects":[]}"#);
    site.restart();
    let runs: Vec<Run> = [(1, slow), (2, slow), (3, quick)]
        .map(|(id, code)| site.agent(id, code).1)
        .into();
    let tickets: Vec<_> = runs
        .iter()
        .map(|run| site.steps.start(&site.world.state, run).unwrap())
        .collect();
    // One look for each program, and the first one's disk is slow.
    let held = site.steps.take_chore().unwrap();
    assert_eq!(Some(site.wait().ticket), tickets[2]);
    assert!(site.steps.take_chore().is_none());
    site.steps.did(held.run());
    let mut both = [site.wait().ticket, site.wait().ticket].map(Some);
    both.sort_unstable();
    assert_eq!(both, tickets[..2]);
}

fn the_starts_that_were_used_least_go() {
    let mut site = Site::with_room(2 * START);
    let program = |number: u32| format!(r#"{{"status":"done","effects":[],"result":{number}}}"#);
    let first = site.add(&program(1));
    let [first_file] = &site.files()[..] else {
        panic!("not one file");
    };
    let first_file = first_file.clone();
    site.add(&program(2));
    // Now the second is the one that was used least.
    let (_, run) = site.agent(1, first);
    site.run(&run);
    site.add(&program(3));
    while site.files().len() > 2 {
        site.go_on();
    }
    assert!(site.files().contains(&first_file));
    let second = site.add(&program(2));
    let (_, run) = site.agent(2, second);
    assert!(matches!(site.run(&run).ran, Ran::Step { .. }));
}

fn a_program_reads_the_state_as_the_turn_found_it() {
    let mut site = Site::new();
    let write = site.add(
        r#"{"status":"done","effects":[{"set":{"name":"v","value":{"a":1}}},
            {"append":{"name":"l","items":[1,"b",3]}}]}"#,
    );
    let (agent, run) = site.agent(1, write);
    let ran = site.run(&run).ran;
    site.save(&run, ran);
    for (asked, answer) in [
        (r#"{"value":"v"}"#, r#"{"a":1}"#),
        (r#"{"length":"l"}"#, "3"),
        (r#"{"length":"none"}"#, "0"),
        (r#"{"list":{"name":"l","from":1,"to":9}}"#, r#"["b",3]"#),
    ] {
        let read = site.add(&format!("?{asked}"));
        let change = AgentChange::Upgrade(read);
        site.world
            .command(Command::Agent { agent, change })
            .unwrap();
        let text = b"1".to_vec();
        let message = Command::Message {
            boundary: HOME,
            name: "1".into(),
            text,
            otherwise_make: None,
        };
        site.world.command(message).unwrap();
        let run = site.world.next_run(agent).unwrap();
        let done = site.run(&run);
        assert_eq!(done.log.lines, [answer]);
        site.save(&run, done.ran);
    }
}

fn a_step_that_breaks_its_worker_says_so() {
    let mut site = Site::new();
    let code = site.add("~");
    let (_, run) = site.agent(1, code);
    let done = site.run(&run);
    assert_eq!(done.ran, Ran::Crashed);
    assert!(done.log.trouble.unwrap().contains("unreachable"));
}

fn nothing_comes_of_what_nobody_wants() {
    let mut site = Site::new();
    let code = site.add(MARK);
    let (ended, late) = site.agent(1, code);
    let (_, run) = site.agent(2, code);
    let ticket = site.steps.start(&site.world.state, &run).unwrap().unwrap();
    site.steps.forget(ticket);
    let running = site.steps.start(&site.world.state, &late).unwrap();
    // An agent that ends while its step runs leaves nothing to make a record from.
    let change = AgentChange::End;
    let agent = ended;
    site.world
        .command(Command::Agent { agent, change })
        .unwrap();
    let done = site.wait();
    assert_eq!(Some(done.ticket), running);
    assert!(!matches!(
        done.ran,
        Ran::Step {
            result: StepResult::Open(_),
            ..
        }
    ));
    assert!(site.steps.take_done().is_empty());
}
