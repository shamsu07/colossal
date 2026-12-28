//! Apps around the agents: the client of `sdk`, in Node, against three real machines. What they do is in
//! `sdk/test/cluster`.

use std::path::Path;
use std::process::{Child, Command};
use std::thread;
use std::time::Duration;

use super::town::Town;
use crate::agents::with_javascript;
use crate::client::wait_until;
use crate::faults::{Faults, setting};
use crate::{Needs, Test};

pub(crate) const TESTS: &[Test] = &[
    (
        "an_app_in_javascript_does_what_people_need",
        Needs::Engine,
        an_app_in_javascript_does_what_people_need,
    ),
    (
        "an_app_in_javascript_is_answered_once_while_everything_dies",
        Needs::Engine,
        an_app_in_javascript_is_answered_once_while_everything_dies,
    ),
];

/// It ends with the test, however that ends.
struct App(Child);

impl App {
    fn start(town: &Town, file: &str) -> Self {
        let doors = [1, 2, 3].map(|id| format!("http://{}", town.machines.door(id)));
        let mut node = Command::new("node");
        // In one process, so that nothing outlives it.
        node.args(["--test", "--test-isolation=none"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join(file))
            .env("COLOSSAL_ADDRESS", doors.join(" "))
            .env("COLOSSAL_KEY", &town.key)
            .env("COLOSSAL_SECONDS", seconds().to_string());
        Self(node.spawn().unwrap())
    }

    fn finish(mut self) {
        let mut status = None;
        wait_until(|| {
            status = self.0.try_wait().unwrap();
            status.is_some()
        });
        assert!(status.is_some_and(|status| status.success()), "{status:?}");
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// How long everything dies.
fn seconds() -> u64 {
    setting("COLOSSAL_SECONDS", 15)
}

fn an_app_in_javascript_does_what_people_need() {
    let town = Town::on(with_javascript(3));
    App::start(&town, "sdk/test/cluster/client.ts").finish();
}

fn an_app_in_javascript_is_answered_once_while_everything_dies() {
    let mut town = Town::on(with_javascript(3));
    let app = App::start(&town, "sdk/test/cluster/faults.ts");
    let mut faults = Faults::new(Duration::from_secs(seconds()));
    while faults.go_on(&mut town.machines, &mut town.people) {
        thread::sleep(Duration::from_millis(5));
    }
    app.finish();
    println!("{faults}");
}
