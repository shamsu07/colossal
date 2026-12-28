//! What someone can do wrong before a machine runs. Each time they hear what it is, and what to do.

use std::fs::{self, Permissions};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt as _;

use crate::home::{Home, change};

#[test]
fn a_new_cluster_never_takes_the_place_of_anything() {
    let home = Home::new();
    home.init("shop");
    let key = fs::read(home.path("shop/cluster.key")).unwrap();
    let failure = home.run("init shop").bad(1);
    assert!(failure.contains("there is something in shop"), "{failure}");
    assert_eq!(fs::read(home.path("shop/cluster.key")).unwrap(), key);

    // Another one of this name elsewhere doesn't cost anyone the key of the first.
    fs::rename(home.path("shop"), home.path("old")).unwrap();
    assert_eq!(home.run("init shop --json").json()["cluster"], "shop-2");
    // That name is for the cluster of `colossal dev`.
    assert_eq!(home.run("init dev --json").json()["cluster"], "dev-2");
    let known = fs::read_to_string(home.path(".config/colossal/clusters.toml")).unwrap();
    assert_eq!(known.matches("key = \"colossal_0_0_").count(), 3, "{known}");
}

#[test]
fn nobody_else_may_read_what_a_new_cluster_is_made_of() {
    let home = Home::new();
    home.init_three("shop");
    let mut folders = vec![home.path("shop"), home.path(".config/colossal")];
    while let Some(folder) = folders.pop() {
        for file in fs::read_dir(folder).unwrap() {
            let file = file.unwrap();
            let mode = file.metadata().unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "{}", file.path().display());
            if file.file_type().unwrap().is_dir() {
                folders.push(file.path());
            }
        }
    }
}

#[test]
fn a_directory_of_0_1_0_is_refused_and_stays_as_it_is() {
    let home = Home::new();
    home.init("shop");
    fs::create_dir(home.path("node-1")).unwrap();
    for (place, directory) in [("node-1", "node-1"), ("shop/data", "shop")] {
        for file in ["journal", "partition-0.store"] {
            fs::write(home.path(place).join(file), "of 0.1.0").unwrap();
        }
        for command in ["serve", "doctor"] {
            let failure = home.run(&format!("{command} {directory}")).bad(1);
            let expected = format!("{place} was written by Colossal 0.1.0");
            assert!(failure.contains(&expected), "{failure}");
        }
        assert_eq!(fs::read_dir(home.path(place)).unwrap().count(), 2);
    }
}

#[test]
fn a_machine_says_what_keeps_it_from_starting() {
    let home = Home::new();
    home.init("shop");
    let failure = home.run("serve shops").bad(1);
    assert!(failure.contains("shops isn't the directory"), "{failure}");

    let door = TcpListener::bind(("127.0.0.1", home.door(1))).unwrap();
    let failure = home.run("serve shop").bad(1);
    let port = home.door(1);
    let expected = format!("another program listens at 127.0.0.1:{port}");
    assert!(failure.contains(&expected), "{failure}");
    let found = home.run("doctor shop");
    assert_eq!(found.code, 1, "{found:?}");
    assert!(found.out.contains("nother program listens"), "{found:?}");
    drop(door);

    let key = home.path("shop/cluster.key");
    fs::set_permissions(&key, Permissions::from_mode(0o644)).unwrap();
    let failure = home.run("serve shop").bad(1);
    assert!(failure.contains("chmod 600 shop/cluster.key"), "{failure}");
    fs::set_permissions(&key, Permissions::from_mode(0o600)).unwrap();

    change(
        &home.path("shop/colossal.toml"),
        "machine = 1",
        "machin = 1",
    );
    let failure = home.run("serve shop").bad(1);
    assert!(failure.contains("machin = 1"), "{failure}");

    fs::remove_file(home.path("release/engine.wasm")).unwrap();
    change(
        &home.path("shop/colossal.toml"),
        "machin = 1",
        "machine = 1",
    );
    let failure = home.run("serve shop").bad(1);
    assert!(failure.contains("missing: engine.wasm"), "{failure}");
}

#[test]
fn several_machines_in_one_directory_are_told_apart() {
    let home = Home::new();
    home.init_three("shop");
    let failure = home.run("serve shop").bad(1);
    assert!(failure.contains("such as shop/1"), "{failure}");
    let settings = home.path("shop/1/colossal.toml");
    let text = fs::read_to_string(&settings).unwrap();
    let machines = text.lines().find(|line| line.starts_with("machines = "));
    change(
        &settings,
        machines.unwrap(),
        r#"machines = ["127.0.0.1:1", "no-such-host.invalid:1"]"#,
    );
    let failure = home.run("serve shop/1").bad(1);
    let expected = "machine 2 can't be found at no-such-host.invalid:1";
    assert!(failure.contains(expected), "{failure}");
}

#[test]
fn a_command_that_cant_be_read_is_told_apart_from_one_that_fails() {
    let home = Home::new();
    for (line, why) in [
        ("sevre shop", "there is no command \"sevre\""),
        ("serve", "DIR is missing"),
        ("status --verbose", "there is no option --verbose"),
        ("init shop --machines a:7000,b:7000", "but these are 2"),
    ] {
        let failure = home.run(line).bad(2);
        assert!(failure.contains(why), "{failure}");
        assert!(failure.contains("--help` "), "{failure}");
    }
    let failure = home.run("sevre --json").bad(2);
    let failure: serde_json::Value = serde_json::from_str(&failure).unwrap();
    assert_eq!(failure["error"]["code"], "typing");
    assert!(!home.path("shop").exists());
}
