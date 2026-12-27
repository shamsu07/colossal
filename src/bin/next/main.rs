//! The command line of Colossal: it starts a machine of a cluster, and it is what people and scripts
//! type to talk to one (`docs/design/kernel.md`, 3.12).
//!
//! [`COMMANDS`] is all that there is. Whatever talks to a cluster does it over HTTP, as everyone
//! else (`docs/http.md`).

use std::env;
use std::fmt::Write as _;
use std::process::ExitCode;

mod arguments;
mod client;
mod clusters;
mod doctor;
mod failure;
mod init;
mod screen;
mod serve;
mod settings;
mod status;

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

const COMMANDS: &[Command] = &[
    Command {
        name: "init",
        reach: Reach::Here,
        usage: "DIR [--machines HOST:PORT,...]",
        about: "make the directory of a machine, or one for each of several",
        example: "colossal init shop --machines 10.0.0.1:7000,10.0.0.2:7000,10.0.0.3:7000",
        run: init::run,
    },
    Command {
        name: "serve",
        reach: Reach::Here,
        usage: "DIR",
        about: "run the machine of this directory",
        example: "colossal serve shop/1",
        run: serve::run,
    },
    Command {
        name: "doctor",
        reach: Reach::Here,
        usage: "DIR",
        about: "find out whether this computer is fit for the machine of this directory",
        example: "colossal doctor shop/1",
        run: doctor::run,
    },
    Command {
        name: "status",
        reach: Reach::Cluster,
        usage: "",
        about: "show the machines of a cluster",
        example: "colossal status",
        run: status::run,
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
            None => screen::print(&help()),
            Some(name) => screen::print(&find(name)?.help()),
        },
        "--version" | "-V" => screen::print(&format!("colossal {}", env!("CARGO_PKG_VERSION"))),
        doctor::DRILL => doctor::drill(&words),
        name => {
            let command = find(name)?;
            if words.iter().any(|word| word == "--help" || word == "-h") {
                screen::print(&command.help());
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
        if self.reach == Reach::Cluster {
            help += "\n\n";
            help += WHERE;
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
