//! The `colossal` program's command line.

use std::process::Command;

use super::*;

#[test]
fn missing_or_unknown_arguments_list_every_subcommand() {
    for args in [&[][..], &["nonsense"]] {
        let output = Command::new(COLOSSAL).args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        let usage = String::from_utf8(output.stderr).unwrap();
        for subcommand in [
            "demo",
            "node",
            "replay",
            "backup",
            "restore",
            "migrate-single",
            "gateway",
        ] {
            let line = format!("colossal {subcommand}");
            assert!(usage.contains(&line), "{subcommand} missing from {usage}");
        }
    }
}

#[test]
fn the_demo_removes_its_own_directory_and_no_other() {
    let tmp = tempfile::tempdir().unwrap();
    let kept = tmp.path().join("colossal-demo");
    fs::create_dir(&kept).unwrap();

    let output = Command::new(COLOSSAL)
        .arg("demo")
        .env("TMPDIR", tmp.path())
        .output()
        .unwrap();

    assert!(output.status.success(), "{output:?}");
    let left: Vec<_> = fs::read_dir(tmp.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(left, [kept]);
}
