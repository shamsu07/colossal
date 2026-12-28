//! `docs/start.md`, as someone follows it who types what it says.

use std::fs;

use crate::home::{Home, Outcome, words};
use crate::ports::Ports;
use crate::providers::Providers;
use crate::terminal::Terminal;

const START: &str = include_str!("../../docs/start.md");
const MACHINES: [&str; 3] = ["there/1", "there/2", "there/3"];

/// What stands in the blocks of a language, up to the part for those who build it themselves.
fn blocks(language: &str) -> Vec<&'static str> {
    let own = START.split("\n## Build it yourself").next().unwrap();
    let fence = format!("```{language}\n");
    let blocks = own.split(&fence).skip(1);
    blocks.map(|it| it.split("```").next().unwrap()).collect()
}

/// A block that has these words.
fn block(language: &str, words: &str) -> &'static str {
    let mut all = blocks(language).into_iter();
    all.find(|it| it.contains(words)).unwrap()
}

fn in_one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The first talk, whose words the guide shows.
fn begin_a_talk(home: &Home, line: &str) -> Terminal {
    let mut terminal = Terminal::start(home.with_npm(&words(line)));
    terminal.read_until("[y/N] ");
    terminal.type_line("y");
    let said = terminal.read_until("next message on.\r\n");
    let expected = block("text", "> hello").split("\n> ").next().unwrap();
    let is_there = in_one_line(&said).contains(&in_one_line(expected));
    assert!(is_there, "{said}");
    terminal.type_line("hello");
    terminal.read_until("you said: hello");
    terminal
}

/// Makes three machines on this computer of those in the line.
fn init(home: &Home, line: &str) {
    let there = line.split(' ').next_back().unwrap();
    let here = Ports::addresses(home.first_port(), 3).replace('\n', ",");
    home.run(&line.replace(there, &here)).good();
    home.move_doors("shop", 3);
}

#[test]
fn a_newcomer_gets_to_an_agent_and_then_to_three_machines() {
    let providers = Providers::new();
    let mut home = Home::new();
    home.write_program_of(&providers);
    home.install_npm();
    fs::create_dir(home.path("there")).unwrap();
    fs::create_dir(home.path("safe")).unwrap();
    fs::write(home.path("tools.toml"), block("toml", "[tools.weather]")).unwrap();
    fs::write(home.path("shop.toml"), block("toml", "[programs]")).unwrap();
    let mut talk = None;
    for line in blocks("sh").into_iter().flat_map(str::lines) {
        match line.strip_prefix("colossal ").unwrap_or(line) {
            line @ "dev agent.ts" if talk.is_none() => talk = Some(begin_a_talk(&home, line)),
            // All of it happens in one directory here, `dev` has a test of its own for keys, and most
            // places where tests run have no systemd.
            "mkdir hello"
            | "cd hello"
            | "export ANTHROPIC_API_KEY=..."
            | "dev agent.ts"
            | "sudo systemctl enable --now colossal" => {}
            line @ "apply tools.toml --cluster dev" => {
                home.run(&format!("{line} --yes")).good();
            }
            line @ "status" => {
                home.run_until(line, "All is well.");
            }
            line @ "apply shop.toml" => {
                let mut apply = home.colossal(&words(&format!("{line} --yes")));
                Outcome::of(apply.env("ANTHROPIC_API_KEY", "sk-ant-secret")).good();
            }
            line @ "send anna hello --program agent" => {
                assert_eq!(home.run(line).good(), "you said: hello\n");
            }
            line @ "doctor shop" => {
                for machine in MACHINES {
                    let doctor = home.run(&line.replace("shop", machine));
                    // What it finds is up to this computer.
                    assert!(matches!(doctor.code, 0 | 1), "{doctor:?}");
                }
            }
            "serve shop" => {
                for machine in MACHINES {
                    home.begin(machine);
                }
                for machine in MACHINES {
                    home.wait_for(machine, "Ready.");
                }
            }
            line if line.starts_with("init shop ") => init(&home, line),
            line if line.starts_with("scp ") || line.starts_with("mv ") => {
                let line = line.replace("scp -rp", "cp -Rp").replace(":shop", "");
                let line = line.replace("/path/to/a/safe/place", "safe");
                Outcome::of(&mut home.shell(&line.replace("10.0.0.", "there/"))).good();
            }
            line => panic!("no test runs {line:?}"),
        }
    }
}
