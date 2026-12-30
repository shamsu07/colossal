//! Clusters of one machine and of three, as `status` shows them.

use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::thread;

use serde_json::json;

use crate::home::{Home, Outcome, change};

#[test]
fn a_machine_runs_after_two_commands() {
    let mut home = Home::new();
    home.init("shop");
    home.serve("shop");
    let status = home.run("status").good();
    let line = "1         alone     leads   well\n";
    assert!(status.contains(line), "{status}");
    let machine = json!({"machine": 1, "role": "leads", "health": "well", "here": true});
    let expected = json!({ "machines": [machine] });
    assert_eq!(home.run("status --json").json(), expected);

    let failure = home.run("serve shop").bad(1);
    assert!(failure.contains("this machine runs already"), "{failure}");
    let healthy = home.run("doctor shop").good();
    assert!(healthy.contains("This machine runs"), "{healthy}");
    // What it keeps is still there for the next start.
    home.kill("shop");
    home.serve("shop");
    home.run("status").good();
}

#[test]
fn three_machines_go_on_without_one_but_not_without_two() {
    let mut home = Home::new();
    home.init_three("shop");
    for machine in ["shop/1", "shop/2", "shop/3"] {
        home.begin(machine);
    }
    for machine in ["shop/1", "shop/2", "shop/3"] {
        home.wait_for(machine, "Ready.");
    }
    let status = home.run_until("status", "All is well.");
    assert_eq!(status.matches("follows").count(), 2, "{status}");
    home.kill("shop/1");
    // The address of the dead one comes first.
    let status = home.run_until("status", "Nobody hears of machine 1.");
    assert!(status.contains("stops if one more is lost"), "{status}");
    home.kill("shop/2");
    let failure = home.run("status").bad(3);
    assert!(failure.contains("nothing runs there"), "{failure}");
    assert!(
        failure.contains("doesn't reach enough of the others"),
        "{failure}"
    );
    home.serve("shop/2");
    home.run_until("status", "Nobody hears of machine 1.");
}

#[test]
fn a_command_goes_nowhere_else_with_the_key() {
    let home = Home::new();
    let bind = || TcpListener::bind("127.0.0.1:0").unwrap();
    let (first, other) = (bind(), bind());
    let [url, elsewhere] =
        [&first, &other].map(|it| format!("http://{}", it.local_addr().unwrap()));
    thread::spawn(move || {
        for connection in first.incoming() {
            let mut connection = connection.unwrap();
            let _ = connection.read(&mut [0; 4_096]);
            let head = format!(
                "HTTP/1.1 302 Found\r\nlocation: {elsewhere}/\r\ncontent-length: 0\r\n\r\n"
            );
            connection.write_all(head.as_bytes()).unwrap();
        }
    });
    let mut status = home.colossal(&["status"]);
    status.env("COLOSSAL_URL", url).env("COLOSSAL_KEY", "a-key");
    let failure = Outcome::of(&mut status).bad(3);
    assert!(failure.contains("isn't Colossal says 302"), "{failure}");
    other.set_nonblocking(true).unwrap();
    assert!(other.accept().is_err());
}

#[test]
fn a_command_takes_its_cluster_from_around_it() {
    let mut home = Home::new();
    home.init("shop");
    home.serve("shop");
    let key = home.run("init other --json").json()["key"].clone();
    // The other one is the newest, but it doesn't run.
    let nobody = format!("127.0.0.1:{}", home.door(3));
    let known = home.path(".config/colossal/clusters.toml");
    change(&known, "127.0.0.1:7400", &nobody);
    home.run("status").bad(3);
    home.run("status --cluster shop").good();
    let failure = home.run("status --cluster shoe").bad(5);
    assert!(failure.contains("other, shop"), "{failure}");

    let url = format!("http://127.0.0.1:{}", home.door(1));
    let with = |url: &str, key: &str| {
        let mut status = home.colossal(&["status"]);
        // Nothing listens there, and it is not to be asked.
        status.env("HTTP_PROXY", "http://127.0.0.1:1");
        Outcome::of(status.env("COLOSSAL_URL", url).env("COLOSSAL_KEY", key))
    };
    let failure = with(&url, key.as_str().unwrap()).bad(4);
    assert!(failure.contains("there is no key"), "{failure}");
    let failure = with(&url, "").bad(1);
    assert!(failure.contains("COLOSSAL_KEY isn't"), "{failure}");
    let failure = with("http://10.0.0.1:7400", "a key").bad(1);
    assert!(failure.contains("could read your key"), "{failure}");
    // The first machine is gone.
    let port = home.door(2);
    let failure = with(&format!("http://127.0.0.1:{port}"), "a key").bad(3);
    assert!(failure.contains("nothing runs there"), "{failure}");
}
