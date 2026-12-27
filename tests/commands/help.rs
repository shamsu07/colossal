//! `--help` says what is true.

use crate::home::Home;

/// The names of all commands, in the order of `--help`.
fn commands(home: &Home) -> Vec<String> {
    let help = home.run("--help").good();
    let lines = help.split("Exit codes:").next().unwrap().lines();
    let names = lines.filter_map(|line| line.strip_prefix("  ")?.split_whitespace().next());
    names.map(str::to_owned).collect()
}

#[test]
fn each_example_does_what_its_command_is_for() {
    let mut home = Home::new();
    let commands = commands(&home);
    assert!(commands.len() >= 4, "{commands:?}");
    for command in commands {
        let help = home.run(&format!("{command} --help")).good();
        assert_eq!(help, home.run(&format!("help {command}")).good());
        let example = help.lines().find_map(|line| line.strip_prefix("Example:"));
        let example = example.unwrap().trim().strip_prefix("colossal ").unwrap();
        assert!(example.starts_with(&command), "{example}");
        match &*command {
            // The port is that of the test.
            "init" => home.init(example.strip_prefix("init ").unwrap()),
            "serve" => home.serve(example.strip_prefix("serve ").unwrap()),
            _ => drop(home.run(example).good()),
        }
    }
}
