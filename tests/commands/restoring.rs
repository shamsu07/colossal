//! What an operator does when all machines are gone, as `docs/keeping.md` says it.

use std::fs;
use std::process::{Child, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::home::{Home, Outcome, PATIENCE, change};
use crate::keeping::{files, on_page, start, three};
use crate::providers::Providers;

const OLD: [&str; 3] = ["shop/1", "shop/2", "shop/3"];
const NEW: [&str; 3] = ["new-shop/1", "new-shop/2", "new-shop/3"];

/// For a call that shouldn't come.
const A_WHILE: Duration = Duration::from_secs(2);

/// Three machines that are gone, and a backup of the second. When it was made, a call of ben's was out.
/// Returns the key of a person who isn't the first, too.
fn gone(providers: &Providers) -> (Home, String) {
    let mut home = three(providers);
    let shop = home.path("shop.toml");
    change(
        &shop,
        "[tools.bookings]",
        "[keys]\ncrm = \"CRM_KEY\"\n\n[people]\nweb = [\"read\", \"write\"]\n\n\
         [tools.bookings]\nkey = { name = \"crm\", header = \"x-api-key\" }",
    );
    let mut apply = home.colossal(&["apply", "shop.toml", "--yes", "--json"]);
    let applied = Outcome::of(apply.env("CRM_KEY", "the-key-of-the-crm")).json();
    let web = applied["keys"]["web"].as_str().unwrap().to_owned();
    home.run("send anna before --program assistant").good();
    // Without the third, the second has to save everything before it counts.
    home.kill("shop/3");
    home.run_until("status", "Nobody hears of machine 3");
    home.run("send ben book --program assistant --wait 0")
        .good();
    let call = providers.next_call();
    home.kill("shop/2");
    home.run("backup shop/2 shop-copy").good();
    home.serve("shop/2");
    home.run("send anna after").good();
    home.kill("shop/1");
    home.kill("shop/2");
    drop(call);
    (home, web)
}

/// The machines of a new cluster at the same addresses, which haven't started yet.
fn make_new(home: &Home) {
    home.init_three("new-shop");
    for machine in NEW {
        home.open_network(machine);
    }
}

fn bring_key(home: &Home, machine: u16) {
    let line = on_page("cp shop/1/cluster.key new-shop/1/cluster.key");
    let line = line.replace("/1", &format!("/{machine}"));
    Outcome::of(&mut home.shell(&line)).good();
}

/// A key of the old cluster works in the new one.
fn check_old_key(home: &Home, key: &str) {
    let mut send = home.colossal(&["send", "anna", "hello"]);
    let url = format!("https://127.0.0.1:{}", home.door(1));
    send.env("COLOSSAL_URL", url).env("COLOSSAL_KEY", key);
    send.env("COLOSSAL_CA", home.path("new-shop/1/ca.pem"));
    assert_eq!(Outcome::of(&mut send).good(), "you said: hello\n");
}

/// People look there first.
fn check_pause(home: &Home, is_paused: bool) {
    home.run_until("status", "is well. The cluster goes on");
    for command in ["status", "stuck"] {
        let shown = home.run(command).good();
        let help = "Everything is paused. This lets it go on:\n  colossal resume\n";
        assert_eq!(shown.contains(help), is_paused, "{command}: {shown}");
        assert!(!(is_paused && shown.contains("All is well")), "{shown}");
        let shown = home.run(&format!("{command} --json")).json();
        assert_eq!(
            shown.get("paused").is_some(),
            is_paused,
            "{command}: {shown}"
        );
    }
}

/// Someone waits for a reply, and the machine that they are connected to dies.
fn wait_through_a_crash(home: &mut Home) -> Child {
    let mut send = home.colossal(&["send", "dora", "hello", "--program", "assistant"]);
    let send = send.stdout(Stdio::piped()).stderr(Stdio::piped());
    let send = send.spawn().unwrap();
    home.run_until("agent dora", "stopped");
    home.kill(NEW[0]);
    home.serve(NEW[0]);
    send
}

fn check_said_once(send: Child) {
    let sent = send.wait_with_output().unwrap();
    assert_eq!(sent.stdout, b"you said: hello\n");
    let said = String::from_utf8(sent.stderr).unwrap();
    assert_eq!(said.matches("Everything is paused").count(), 1, "{said}");
}

#[test]
fn a_new_cluster_goes_on_with_a_backup_once_a_person_says_so() {
    let providers = Providers::new();
    let (mut home, web) = gone(&providers);
    on_page("colossal init new-shop --machines");
    make_new(&home);
    let copy = files(&home.path("shop-copy"));

    let without = home.run(on_page("restore shop-copy new-shop/1")).good();
    assert!(
        without.contains("doesn't open the keys of your tools"),
        "{without}"
    );
    bring_key(&home, 1);
    let mut records = Vec::new();
    for machine in [2, 3] {
        bring_key(&home, machine);
        let line = format!("restore shop-copy new-shop/{machine}");
        let restored = home.run(&line).good();
        assert!(
            restored.contains("Whatever came after that is gone"),
            "{restored}"
        );
        assert!(restored.contains("have to stay off for good"), "{restored}");
        assert!(!restored.contains("doesn't open"), "{restored}");
        let (_, record) = restored.split_once("as record ").unwrap();
        records.push(record.split_once('.').unwrap().0.to_owned());
    }
    let same = |record: &String| without.contains(&format!("as record {record}."));
    assert!(records.iter().all(same), "{records:?}: {without}");
    let refused = home.run("restore shop-copy new-shop/1").bad(1);
    assert!(refused.contains("there is something in"), "{refused}");
    assert_eq!(files(&home.path("shop-copy")), copy);

    start(&mut home, &NEW);
    let anna = home.run("agent anna").good();
    assert!(anna.contains("before") && !anna.contains("after"), "{anna}");
    home.run("send carl think --program assistant --wait 0")
        .good();
    let send = wait_through_a_crash(&mut home);
    check_pause(&home, true);
    let why = home.run("why carl").good();
    assert!(why.contains("A boundary around it is paused"), "{why}");
    let stuck = home.run(on_page("stuck")).good();
    assert!(
        stuck.contains("nobody knows whether it happened"),
        "{stuck}"
    );
    assert!(providers.call_within(A_WHILE).is_none(), "a call went out");

    let settle = format!("settle {} --happened no", home.proposed("settle"));
    home.run(&settle).good();
    let asked = home.run(on_page("resume")).bad(2);
    assert!(asked.contains("--yes"), "{asked}");
    home.run("resume --yes").good();
    let refused = home.run("resume --yes").bad(6);
    assert!(refused.contains("boundary is in no state"), "{refused}");
    providers.next_call().answer("a thought");
    home.run_until("agent carl", "a thought");
    check_said_once(send);
    check_pause(&home, false);
    home.run("send ben book --wait 0").good();
    providers.next_call().answer("table 4");
    home.run_until("agent ben", "table 4");
    check_old_key(&home, &web);
}

/// Its log can have other entries with the numbers and terms of the new ones.
#[test]
fn an_old_machine_never_takes_part_in_the_new_cluster() {
    let providers = Providers::new();
    let (mut home, _) = gone(&providers);
    make_new(&home);
    for machine in [1, 2] {
        bring_key(&home, machine);
        home.run(&format!("restore shop-copy new-shop/{machine}"))
            .good();
    }
    // It is where the new third one should be, and calls the others too.
    home.begin(OLD[2]);
    start(&mut home, &NEW[..2]);
    home.run("resume --yes").good();
    home.run("send anna hello").good();
    let status = home.run_until("status", "The cluster goes on");
    assert!(status.contains("Nobody hears of machine 3"), "{status}");
    for (machine, other) in [(NEW[0], 3), (NEW[1], 3), (OLD[2], 1), (OLD[2], 2)] {
        let address = format!("127.0.0.1:{}", home.first_port() + other - 1);
        let refused = "invalid peer certificate";
        let words = format!("no connection to machine {other} at {address}: {refused}");
        home.wait_for(machine, &words);
    }
    assert!(!home.said(OLD[2]).contains("Ready."));
}

#[test]
fn a_restore_that_is_interrupted_can_be_done_again() {
    let providers = Providers::new();
    let mut home = Home::with_shop(&providers);
    home.run("send anna before --program assistant").good();
    home.kill("shop");
    home.run("backup shop shop-copy").good();
    let end = Instant::now() + PATIENCE;
    let (mut tries, mut halves) = (0, 0);
    while tries < 10 || halves == 0 {
        assert!(Instant::now() < end, "none was interrupted in the middle");
        home.init("new-shop");
        let data = home.path("new-shop/data");
        let mut restore = home.colossal(&["restore", "shop-copy", "new-shop"]);
        let mut restore = restore.stdout(Stdio::null()).spawn().unwrap();
        while !data.join("unfinished").exists() && restore.try_wait().unwrap().is_none() {}
        thread::sleep(Duration::from_millis(tries % 10));
        restore.kill().unwrap();
        restore.wait().unwrap();
        if !data.join("journal").exists() {
            halves += 1;
            home.run("restore shop-copy new-shop").good();
        }
        home.serve("new-shop");
        home.run_until("agent anna", "before");
        home.kill("new-shop");
        let refused = home.run("replay new-shop").bad(1);
        assert!(
            refused.contains("began with a backup never had it"),
            "{refused}"
        );
        fs::remove_dir_all(home.path("new-shop")).unwrap();
        tries += 1;
    }
}

#[test]
fn a_directory_that_no_machine_has_used_is_no_backup() {
    let home = Home::new();
    home.init("shop");
    let refused = home.run("backup shop shop-copy").bad(1);
    assert!(refused.contains("this machine has never run"), "{refused}");
    assert!(!home.path("shop-copy").exists());
    let refused = home.run("restore shop-cpoy shop").bad(1);
    assert!(
        refused.contains("shop-cpoy can't be used: it isn't whole"),
        "{refused}"
    );
}
