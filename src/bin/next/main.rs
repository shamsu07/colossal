//! The command line of Colossal: it starts a machine of a cluster, and it is what people and scripts
//! type to talk to one (`docs/design/kernel.md`, 3.12).
//!
//! [`COMMANDS`] is all that there is. Whatever talks to a cluster does it over HTTP, as everyone
//! else (`docs/http.md`).

#![warn(clippy::print_stdout, clippy::print_stderr)]

use std::env;
use std::fmt::Write as _;
use std::process::ExitCode;

mod agents;
mod apply;
mod arguments;
mod ask;
mod backup;
mod check;
mod choose;
mod client;
mod clusters;
mod control;
mod dev;
mod doctor;
mod failure;
mod init;
mod paused;
mod programs;
mod replay;
mod restore;
mod screen;
mod send;
mod serve;
mod settings;
mod shell;
mod status;
mod stuck;
mod time;
mod voice;

use arguments::{Arguments, unreadable};
use failure::{Kind, Result};
use screen::{Form, Screen};

struct Command {
    name: &'static str,
    reach: Reach,
    /// [`arguments`] says how to read it.
    usage: &'static str,
    /// What it does, after "it can".
    about: &'static str,
    example: &'static str,
    run: fn(&Arguments, Screen) -> Result<()>,
}

/// What a command works on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// This computer.
    Here,
    /// A cluster, wherever that is.
    Cluster,
}

/// What else someone has to know before they run a command.
const NOTES: [(&str, &str); 2] = [
    (
        "dev",
        "If ANTHROPIC_API_KEY or OPENAI_API_KEY is set, the provider is paid, $1 a day at most unless you\n\
         change that. To go without, and talk with a made-up model:\n\
         \x20         ANTHROPIC_API_KEY= colossal dev agent.ts",
    ),
    (
        "serve",
        "What programs log goes to the standard output, a line of JSON for each, and what the machine has to\n\
         say goes to the standard error.",
    ),
];

const COMMANDS: &[Command] = &[
    Command {
        name: "init",
        reach: Reach::Here,
        usage: "DIR [--machines HOST:PORT,...]",
        about: "make the directory of a machine, or one for each of several",
        example: "colossal init shop",
        run: init::run,
    },
    Command {
        name: "serve",
        reach: Reach::Here,
        usage: "DIR",
        about: "run the machine of this directory",
        example: "colossal serve shop",
        run: serve::run,
    },
    Command {
        name: "dev",
        reach: Reach::Here,
        usage: "FILE [--yes]",
        about: "talk with the agent of this file, and again after each change of it",
        example: "colossal dev agent.ts",
        run: dev::run,
    },
    Command {
        name: "doctor",
        reach: Reach::Here,
        usage: "DIR",
        about: "find out whether this computer is fit for the machine of this directory",
        example: "colossal doctor shop",
        run: doctor::run,
    },
    Command {
        name: "backup",
        reach: Reach::Here,
        usage: "DIR COPY",
        about: "copy what the stopped machine of this directory keeps",
        example: "colossal backup shop shop-copy",
        run: backup::run,
    },
    Command {
        name: "restore",
        reach: Reach::Here,
        usage: "COPY DIR",
        about: "go on with a backup in a new cluster, after all machines were lost",
        example: "colossal restore shop-copy new-shop",
        run: restore::run,
    },
    Command {
        name: "check",
        reach: Reach::Here,
        usage: "DIR",
        about: "find out whether a stopped machine or a backup is as it was written",
        example: "colossal check shop-copy",
        run: check::run,
    },
    Command {
        name: "replay",
        reach: Reach::Here,
        usage: "DIR [AGENT]",
        about: "run what agents did on a stopped machine again, and see that it comes to the same",
        example: "colossal replay shop",
        run: replay::run,
    },
    Command {
        name: "use",
        reach: Reach::Here,
        usage: "[NAME] [--url URL,...] [--ca FILE] [--yes]",
        about: "choose the cluster that commands talk to, or get to know another one",
        example: "colossal use shop",
        run: choose::run,
    },
    Command {
        name: "status",
        reach: Reach::Cluster,
        usage: "",
        about: "show the machines of a cluster",
        example: "colossal status",
        run: status::run,
    },
    Command {
        name: "apply",
        reach: Reach::Cluster,
        usage: "FILE [--dry-run] [--yes] [--in PLACE]",
        about: "make limits, tools, programs, people and boundaries what a file says",
        example: "colossal apply shop.toml --yes",
        run: apply::run,
    },
    Command {
        name: "deploy",
        reach: Reach::Cluster,
        usage: "FILE [--name PROGRAM] [--in PLACE]",
        about: "put a program, or a new version of it",
        example: "colossal deploy assistant.js",
        run: programs::deploy,
    },
    Command {
        name: "rollback",
        reach: Reach::Cluster,
        usage: "PROGRAM [--to VERSION] [--in PLACE]",
        about: "go back to the version before",
        example: "colossal rollback assistant",
        run: programs::rollback,
    },
    Command {
        name: "send",
        reach: Reach::Cluster,
        usage: "AGENT TEXT [--program PROGRAM] [--wait SECONDS] [--id ID] [--in PLACE]",
        about: "write to an agent, and wait for its reply",
        example: "colossal send anna \"Where is order 1077?\" --program assistant",
        run: send::run,
    },
    Command {
        name: "agents",
        reach: Reach::Cluster,
        usage: "[--most NUMBER] [--in PLACE]",
        about: "list agents",
        example: "colossal agents",
        run: agents::list,
    },
    Command {
        name: "agent",
        reach: Reach::Cluster,
        usage: "AGENT [--in PLACE]",
        about: "show an agent and its last turns",
        example: "colossal agent anna",
        run: agents::one,
    },
    Command {
        name: "why",
        reach: Reach::Cluster,
        usage: "AGENT [--in PLACE]",
        about: "say why an agent does nothing, or what it does",
        example: "colossal why anna",
        run: agents::why,
    },
    Command {
        name: "stuck",
        reach: Reach::Cluster,
        usage: "[--most NUMBER] [--in PLACE]",
        about: "show what goes on only when a person does something",
        example: "colossal stuck",
        run: stuck::list,
    },
    Command {
        name: "answer",
        reach: Reach::Cluster,
        usage: "QUESTION TEXT",
        about: "answer a question of an agent",
        example: "colossal answer 8d1f0c5e2b7a4963-205-1-1-0-0 \"Two.\"",
        run: stuck::answer,
    },
    Command {
        name: "agree",
        reach: Reach::Cluster,
        usage: "CALL [--request HASH]",
        about: "let a call go out, after you have seen it",
        example: "colossal agree 37c9a04e6d15b28f-202-5-1-0-1",
        run: stuck::agree,
    },
    Command {
        name: "refuse",
        reach: Reach::Cluster,
        usage: "CALL",
        about: "keep a call from going out",
        example: "colossal refuse 37c9a04e6d15b28f-202-5-1-0-1",
        run: stuck::refuse,
    },
    Command {
        name: "settle",
        reach: Reach::Cluster,
        usage: "CALL --happened yes|no [--cost DOLLARS] [--answer TEXT]",
        about: "say what became of a call of which nobody knows whether it happened",
        example: "colossal settle 37c9a04e6d15b28f-202-5-1-0-1 --happened no",
        run: stuck::settle,
    },
    Command {
        name: "hold",
        reach: Reach::Cluster,
        usage: "AGENT [--in PLACE]",
        about: "keep an agent from taking steps",
        example: "colossal hold anna",
        run: control::hold,
    },
    Command {
        name: "resume",
        reach: Reach::Cluster,
        usage: "[AGENT] [--yes] [--in PLACE]",
        about: "let an agent that is held go on, or without one all that is paused",
        example: "colossal resume anna",
        run: control::resume,
    },
    Command {
        name: "end",
        reach: Reach::Cluster,
        usage: "AGENT [--yes] [--in PLACE]",
        about: "end an agent and all that it keeps",
        example: "colossal end anna --yes",
        run: control::end,
    },
];

/// How a command finds its cluster.
const WHERE: &str = "\
Which cluster it talks to, and with which key:
  --cluster NAME              one that this computer knows, as `colossal init` told it
  COLOSSAL_URL, COLOSSAL_KEY  the addresses of its machines, with commas, and a key
  COLOSSAL_CA                 the `ca.pem` of the cluster, unless a public authority signed for it
  or else the last one that this computer got to know";

impl Reach {
    const ALL: [Self; 2] = [Self::Here, Self::Cluster];

    /// The options that all such commands take.
    fn usage(self) -> &'static str {
        match self {
            Self::Here => "[--json]",
            Self::Cluster => "[--cluster NAME] [--json]",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Here => "On a machine",
            Self::Cluster => "From anywhere",
        }
    }
}

fn main() -> ExitCode {
    let words: Vec<String> = env::args().skip(1).collect();
    let is_json = words.iter().take_while(|word| *word != "--");
    let form = if is_json.into_iter().any(|word| word == "--json") {
        Form::Json
    } else {
        Form::Text
    };
    let screen = Screen::new(form);
    match run(words, screen) {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            screen.fail(&failure);
            failure.kind.exit_code().into()
        }
    }
}

fn run(words: Vec<String>, screen: Screen) -> Result<()> {
    let mut words = words.into_iter();
    let name = words.next().unwrap_or_else(|| "--help".into());
    let words: Vec<String> = words.collect();
    match &*name {
        "--help" | "-h" | "help" => match words.first() {
            None => screen::print(help()),
            Some(name) => screen::print(find(name)?.help()),
        },
        "--version" | "-V" => screen::print(format!("colossal {}", env!("CARGO_PKG_VERSION"))),
        doctor::DRILL => doctor::drill(&words),
        name => {
            let command = find(name)?;
            if words.iter().any(|word| word == "--help" || word == "-h") {
                screen::print(command.help());
                return Ok(());
            }
            let usages = [command.usage, command.reach.usage()];
            let arguments =
                Arguments::read(usages, words).map_err(|why| unreadable(command.name, why))?;
            (command.run)(&arguments, screen)?;
        }
    }
    Ok(())
}

fn find(name: &str) -> Result<&'static Command> {
    let command = COMMANDS.iter().find(|command| command.name == name);
    command.ok_or_else(|| {
        let next = "`colossal --help` lists all commands.";
        failure::Failure::typing(format!("there is no command {name:?}"), next)
    })
}

impl Command {
    fn help(&self) -> String {
        let Self {
            name,
            about,
            example,
            ..
        } = self;
        let usage = [name, self.usage, self.reach.usage()].map(str::trim);
        let usage = usage.into_iter().filter(|part| !part.is_empty());
        let usage = usage.collect::<Vec<_>>().join(" ");
        let first = about[..1].to_uppercase();
        let about = &about[1..];
        let mut help =
            format!("{first}{about}.\n\nUsage:    colossal {usage}\nExample:  {example}");
        let notes = NOTES.iter().filter(|(command, _)| command == name);
        let notes = notes.map(|(_, note)| *note);
        for note in notes.chain((self.reach == Reach::Cluster).then_some(WHERE)) {
            help += "\n\n";
            help += note;
        }
        help
    }
}

fn help() -> String {
    let mut help = String::from("Colossal runs AI agents on machines that you own.\n");
    for reach in Reach::ALL {
        let _ = writeln!(help, "\n{}:", reach.title());
        for command in COMMANDS.iter().filter(|command| command.reach == reach) {
            let _ = writeln!(help, "  {:<10}{}", command.name, command.about);
        }
    }
    help += "\n`colossal COMMAND --help` shows how one goes, with an example.\n\nExit codes:\n  0  it is done\n";
    for kind in Kind::ALL {
        let _ = writeln!(help, "  {}  {}", kind.exit_code(), kind.meaning());
    }
    help.trim_end().to_owned()
}
