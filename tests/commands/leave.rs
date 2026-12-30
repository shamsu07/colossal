//! Machines that are asked to end, by Ctrl-C or by the system.

use std::thread;
use std::time::{Duration, Instant};

use rustix::process::Signal;

use crate::home::Home;
use crate::providers::Providers;

#[test]
fn a_machine_that_is_asked_to_end_waits_for_its_calls() {
    let providers = Providers::new();
    let mut home = Home::with_shop(&providers);
    home.run("send anna book --program assistant --wait 0")
        .good();
    let call = providers.next_call();
    home.signal("shop", Signal::INT);
    home.wait_for("shop", "Leaving.");
    thread::sleep(Duration::from_millis(500));
    call.answer("table 4");
    assert_eq!(home.see_off("shop"), Some(0));
    home.serve("shop");
    home.run_until("agent anna", "table 4");
}

#[test]
fn a_machine_that_is_asked_twice_ends_at_once() {
    let providers = Providers::new();
    let mut home = Home::with_shop(&providers);
    home.run("send anna book --program assistant --wait 0")
        .good();
    let _call = providers.next_call();
    home.signal("shop", Signal::TERM);
    home.wait_for("shop", "Leaving.");
    let start = Instant::now();
    home.signal("shop", Signal::TERM);
    assert_eq!(home.see_off("shop"), Some(1));
    // Else it would wait for twenty seconds.
    assert!(start.elapsed() < Duration::from_secs(10));
    home.serve("shop");
    home.run_until("stuck", "nobody knows whether it happened");
}
