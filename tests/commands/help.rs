//! `--help` says what is true.

use std::fs;

use rustix::process::Signal;

use crate::home::{Home, change};
use crate::providers::Providers;
use crate::terminal::Terminal;

/// The names of all commands, in the order of `--help`.
fn commands(home: &Home) -> Vec<String> {
    let help = home.run("--help").good();
    let lines = help.split("Exit codes:").next().unwrap().lines();
    let names = lines.filter_map(|line| line.strip_prefix("  ")?.split_whitespace().next());
    names.map(str::to_owned).collect()
}

fn example(home: &Home, command: &str) -> String {
    let help = home.run(&format!("{command} --help")).good();
    assert_eq!(help, home.run(&format!("help {command}")).good());
    let example = help.lines().find_map(|line| line.strip_prefix("Example:"));
    let example = example.unwrap().trim().strip_prefix("colossal ").unwrap();
    assert!(example.starts_with(command), "{example}");
    example.to_owned()
}

/// Runs the example with what waits now in place of the one that is in it.
fn run_for(home: &Home, command: &str) -> String {
    let example = example(home, command);
    let id = example.split_whitespace().nth(1).unwrap();
    example.replace(id, &home.proposed(command))
}

fn run_while_stopped(home: &mut Home, line: &str) {
    home.signal("shop", Signal::INT);
    assert_eq!(home.see_off("shop"), Some(0));
    home.run(line).good();
    home.serve("shop");
}

#[test]
fn each_example_does_what_its_command_is_for() {
    let mut home = Home::new();
    let providers = Providers::new();
    let commands = commands(&home);
    assert!(commands.len() >= 20, "{commands:?}");
    for command in commands {
        let line = example(&home, &command);
        match &*command {
            // The port is that of the test.
            "init" => {
                home.init(line.strip_prefix("init ").unwrap());
                home.open_network("shop");
                home.write_shop(&providers);
                change(
                    &home.path("shop.toml"),
                    "[tools.bookings]",
                    "[tools.bookings]\nask_first = true",
                );
            }
            "dev" => {
                home.install_bundler();
                fs::write(home.path("agent.ts"), "").unwrap();
                home.write_program_of(&providers);
                home.run(&line).good();
            }
            "serve" => home.serve(line.strip_prefix("serve ").unwrap()),
            "backup" | "replay" => run_while_stopped(&mut home, &line),
            "restore" => {
                home.run("init new-shop").good();
                home.run(&line).good();
                home.run("use shop").good();
            }
            "answer" => {
                home.run("send ben \"ask How many?\" --program assistant --wait 0")
                    .good();
                home.run(&run_for(&home, &command)).good();
            }
            "agree" => {
                home.run("send ben book --wait 0").good();
                let mut terminal = Terminal::new(&home, &run_for(&home, &command));
                terminal.read_until("[y/N] ");
                terminal.type_line("yes");
                assert_eq!(terminal.end().0, 0);
                // It is lost, for `settle`.
                drop(providers.next_call());
            }
            "refuse" => {
                home.run("send carl book --program assistant --wait 0")
                    .good();
                home.run(&run_for(&home, &command)).good();
            }
            "settle" => drop(home.run(&run_for(&home, &command)).good()),
            "deploy" => {
                let file = home.path("assistant.js");
                let program = fs::read_to_string(&file).unwrap() + "\n";
                fs::write(file, program).unwrap();
                home.run(&line).good();
            }
            _ => drop(home.run(&line).good()),
        }
    }
}
