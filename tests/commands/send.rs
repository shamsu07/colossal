//! Messages and their replies.

use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use colossal_core::Time;
use colossal_door::RequestName;
use serde_json::json;

use crate::home::Home;
use crate::providers::Providers;
use crate::terminal::Terminal;

#[test]
fn a_reply_is_all_that_a_script_reads() {
    let providers = Providers::new();
    let home = Home::with_shop(&providers);
    let reply = home.run("send anna \"Where is order 1077?\" --program assistant");
    assert_eq!(reply.good(), "It left on Monday.\n");
    let reply = home.run("send anna hello --json").json();
    assert_eq!(
        (&reply["state"], &reply["reply"]),
        (&json!("answered"), &json!("you said: hello"))
    );

    let failure = home.run("send ben hello").bad(5);
    assert!(failure.contains("no such agent: ben"), "{failure}");
    let failure = home.run("send anna throw").bad(7);
    assert!(failure.contains("TypeError: x is undefined"), "{failure}");
    assert!(failure.contains("colossal why anna"), "{failure}");
    let failure = home.run("send anna throw --json").bad(7);
    assert!(failure.contains(r#""code":"threw""#), "{failure}");
}

#[test]
fn a_message_that_is_sent_again_is_there_once() {
    let providers = Providers::new();
    let home = Home::with_shop(&providers);
    let failure = home
        .run("send anna think --program assistant --wait 1")
        .bad(8);
    let id = failure.split('`').nth(1).unwrap().to_owned();
    let call = providers.next_call();
    let line = format!("send anna think --program assistant {id}");
    thread::scope(|scope| {
        let again = scope.spawn(|| home.run(&line).good());
        // It listens before the answer comes, or after.
        thread::sleep(Duration::from_millis(100));
        call.answer("A quiet week.");
        assert_eq!(again.join().unwrap(), "A quiet week.\n");
    });
    assert_eq!(home.run("agent anna --json").json()["turn"], 1);

    // Nobody waits here at all.
    let sent = home.run("send anna hello --wait 0 --json").json();
    let id = sent["id"].as_str().unwrap();
    let reply = home.run(&format!("send anna hello --id {id}"));
    assert_eq!(reply.good(), "you said: hello\n");
    assert_eq!(home.run("agent anna --json").json()["turn"], 2);
}

/// An id that was made so long ago.
fn id_of(before: Duration) -> String {
    let made = SystemTime::now() - before;
    let made = made.duration_since(UNIX_EPOCH).unwrap().as_millis();
    let made = Time(u64::try_from(made).unwrap());
    RequestName::new(made, 7).to_string()
}

#[test]
fn a_reply_is_still_there_when_the_id_is_too_old_to_send() {
    const HOUR: Duration = Duration::from_secs(3_600);
    let providers = Providers::new();
    let home = Home::with_shop(&providers);
    // It gets there in time, and is too old soon after.
    let left = Duration::from_secs(12);
    let sent = Instant::now();
    let id = id_of(HOUR.saturating_sub(left));
    let line = format!("send anna \"ask How many?\" --program assistant --id {id}");
    home.run(&format!("{line} --wait 0")).good();
    thread::sleep(left.saturating_sub(sent.elapsed()) + Duration::from_millis(100));
    let again = home.run(&format!("{line} --wait 0")).good();
    assert!(again.contains("anna has it."), "{again}");
    let failure = home.run(&format!("{line} --wait 1")).bad(8);
    assert!(failure.contains(&format!("--id {id}")), "{failure}");
    let question = home.proposed("answer");
    thread::scope(|scope| {
        let waits = scope.spawn(|| home.run(&line).good());
        home.run(&format!("answer {question} seven")).good();
        assert_eq!(waits.join().unwrap(), "seven\n");
    });
    assert_eq!(home.run("agent anna --json").json()["turn"], 1);

    // Nobody knows of this one, and nothing is sent.
    let failure = home.run(&format!("send anna hello --id {}", id_of(2 * HOUR)));
    let failure = failure.bad(5);
    assert!(failure.contains("nobody can tell any more"), "{failure}");
    assert!(failure.contains("`colossal agent anna`"), "{failure}");
    assert_eq!(home.run("agent anna --json").json()["turn"], 1);
}

#[test]
fn words_come_as_the_model_says_them() {
    let providers = Providers::new();
    let home = Home::with_shop(&providers);
    let mut terminal = Terminal::new(&home, "send anna think --program assistant");
    let mut call = providers.next_call();
    call.say("A quiet ");
    terminal.read_until("A quiet ");
    call.say("week\u{1b}[2J.");
    terminal.read_until("week\u{fffd}[2J.");
    call.answer("Another reply.");
    let (code, text) = terminal.end();
    assert_eq!((code, text.trim()), (0, "Another reply."));

    // What was heard already isn't said twice.
    let mut terminal = Terminal::new(&home, "send anna think");
    let mut call = providers.next_call();
    call.say("Done.");
    terminal.read_until("Done.");
    call.answer("Done.");
    let (code, text) = terminal.end();
    assert_eq!((code, text.trim()), (0, ""));
}

#[test]
fn whoever_stops_waiting_hears_how_to_come_back() {
    let providers = Providers::new();
    let home = Home::with_shop(&providers);
    let terminal = Terminal::new(&home, "send anna think --program assistant");
    let call = providers.next_call();
    terminal.interrupt();
    let (code, text) = terminal.end();
    assert_eq!(code, 8, "{text}");
    let id = text.split('`').nth(1).unwrap();
    call.answer("Here.");
    let reply = home.run(&format!("send anna think --program assistant {id}"));
    assert_eq!(reply.good(), "Here.\n");
}

#[test]
fn a_reply_comes_even_if_the_machine_that_was_asked_is_lost() {
    let providers = Providers::new();
    let mut home = Home::new();
    home.init_three("shop");
    let machines = ["shop/1", "shop/2", "shop/3"];
    for machine in machines {
        home.open_network(machine);
        home.begin(machine);
    }
    for machine in machines {
        home.wait_for(machine, "Ready.");
    }
    home.run_until("status", "All is well.");
    home.furnish(&providers);
    let mut terminal = Terminal::new(&home, "send anna \"ask How many?\" --program assistant");
    let stuck = home.run_until("stuck", "How many?");
    // Commands ask the first machine first.
    home.kill("shop/1");
    let question = stuck
        .split_whitespace()
        .skip_while(|word| *word != "answer")
        .nth(1);
    let answer = format!("answer {} Two.", question.unwrap());
    home.run(&answer).good();
    terminal.read_until("Two.");
    assert_eq!(terminal.end().0, 0);
}
