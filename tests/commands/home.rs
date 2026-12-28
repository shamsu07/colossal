//! Someone's computer: a release that is unpacked there, their files, and the machines that they run.

use std::collections::BTreeMap;
use std::fs::{self, File, Permissions};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::{Duration, Instant};
use std::{env, thread};

use rustix::process::{Pid, Signal, kill_process_group};
use serde_json::Value;
use tempfile::TempDir;

use crate::ports::Ports;
use crate::providers::Providers;
use crate::script;

/// Its programs are what their steps come to.
const ENGINE: &str = include_str!("../../crates/steps/tests/steps/engine.wat");
/// What a well engine makes of the probe that a release has.
const ADAPTER: &str = r#"{"status":"done","result":[2,4,6],"effects":[]}"#;
const BUNDLER: &str = r#"#!/bin/sh
echo "$@" >> "$HOME/bundled.txt"
if [ "$1" = --lines ]; then /usr/bin/sed 's/at x/in your file/'; exit; fi
if [ -e "$HOME/mistake" ]; then echo "agent.ts:1:1: a mistake" >&2; exit 1; fi
/bin/mkdir -p "$(/usr/bin/dirname "$3")"
/bin/cp "$HOME/program.js" "$3"
echo '{"warnings": [], "files": ["agent.ts"], "tools": ["anthropic", "crm", "openai"]}'
"#;
const NPM: &str = r#"#!/bin/sh
echo "$@" > "$HOME/npm.txt"
if [ -e "$HOME/offline" ]; then echo "no network" >&2; exit 1; fi
/bin/cp -R "$HOME/library" node_modules
"#;
/// For anything that isn't about time.
pub(crate) const PATIENCE: Duration = Duration::from_secs(60);

pub(crate) struct Home {
    folder: TempDir,
    ports: Ports,
    machines: BTreeMap<String, Child>,
}

/// What came of a command.
#[derive(Debug)]
pub(crate) struct Outcome {
    pub(crate) code: i32,
    pub(crate) out: String,
    pub(crate) error: String,
}

impl Outcome {
    /// What it printed, if it did what it should.
    pub(crate) fn good(self) -> String {
        assert_eq!(self.code, 0, "{self:?}");
        self.out
    }

    /// What it complained of, if it ended with this code.
    pub(crate) fn bad(self, code: i32) -> String {
        assert_eq!(self.code, code, "{self:?}");
        assert_eq!(self.out, "", "{self:?}");
        self.error
    }

    pub(crate) fn json(self) -> Value {
        serde_json::from_str(&self.good()).unwrap()
    }
}

impl Home {
    pub(crate) fn new() -> Self {
        let home = Self {
            folder: tempfile::tempdir().unwrap(),
            ports: Ports::new(),
            machines: BTreeMap::new(),
        };
        let own = Path::new(env!("CARGO_BIN_EXE_colossal-next"));
        let release = home.path("release");
        fs::create_dir(&release).unwrap();
        fs::copy(own, home.program()).unwrap();
        for name in ["worker", "gateway", "door"] {
            let built = own.with_file_name(name);
            fs::copy(&built, release.join(name)).unwrap_or_else(|error| {
                panic!(
                    "{}: {error}. Run `cargo build --workspace`",
                    built.display()
                )
            });
        }
        fs::write(release.join("engine.wasm"), wat::parse_str(ENGINE).unwrap()).unwrap();
        fs::write(release.join("adapter.js"), ADAPTER).unwrap();
        home
    }

    /// That of agents in JavaScript, in the place of the made-up one.
    pub(crate) fn take_real_engine(&self) {
        let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("engine/target");
        for name in ["engine.wasm", "adapter.js"] {
            fs::copy(target.join(name), self.path("release").join(name)).unwrap();
        }
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    fn program(&self) -> PathBuf {
        self.path("release").join("colossal")
    }

    /// The program in this folder, as if nothing were set around it.
    pub(crate) fn colossal(&self, words: &[&str]) -> Command {
        let mut command = Command::new(self.program());
        command.args(words);
        self.settle(command)
    }

    /// A shell that knows the program and nothing else, and what someone typed there.
    pub(crate) fn shell(&self, line: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", line]);
        let mut command = self.settle(command);
        command.env(
            "PATH",
            format!("{}:/usr/bin:/bin", self.path("release").display()),
        );
        command
    }

    fn settle(&self, mut command: Command) -> Command {
        command
            .current_dir(self.folder.path())
            .env_clear()
            .env("HOME", self.folder.path())
            .stdin(Stdio::null());
        command
    }

    /// Runs a line as a shell takes it, but for quotes, which it knows only around a whole word.
    pub(crate) fn run(&self, line: &str) -> Outcome {
        Outcome::of(&mut self.colossal(&words(line)))
    }

    /// One machine that runs, with an agent's program and its tools.
    pub(crate) fn with_shop(providers: &Providers) -> Self {
        let mut home = Self::new();
        home.init("shop");
        home.open_network("shop");
        home.serve("shop");
        home.furnish(providers);
        home
    }

    /// The providers of tests are on this computer.
    pub(crate) fn open_network(&self, directory: &str) {
        let settings = self.path(directory).join("colossal.toml");
        change(&settings, "# network = ", "network = ");
    }

    /// A bundler in the place of the real one, which needs Node. What it makes of any file is `program.js`,
    /// and `bundled.txt` has how it was called.
    pub(crate) fn install_bundler(&self) {
        let bin = self.path("node_modules/.bin");
        fs::create_dir_all(&bin).unwrap();
        write_program(&bin.join("colossal-bundle"), BUNDLER);
    }

    /// What that bundler makes of any file.
    pub(crate) fn write_program_of(&self, providers: &Providers) {
        fs::write(self.path("program.js"), script::program(providers)).unwrap();
    }

    /// An npm that brings that bundler with the library. `npm.txt` has how it was called.
    pub(crate) fn install_npm(&self) {
        self.install_bundler();
        fs::rename(self.path("node_modules"), self.path("library")).unwrap();
        fs::create_dir(self.path("bin")).unwrap();
        write_program(&self.path("bin/npm"), NPM);
    }

    /// The program where that npm is.
    pub(crate) fn with_npm(&self, words: &[&str]) -> Command {
        let mut command = self.colossal(words);
        command.env("PATH", self.path("bin"));
        command
    }

    pub(crate) fn furnish(&self, providers: &Providers) {
        self.write_shop(providers);
        self.run("apply shop.toml --yes").good();
    }

    /// A file to apply, and the program that it names.
    pub(crate) fn write_shop(&self, providers: &Providers) {
        fs::write(self.path("assistant.js"), script::program(providers)).unwrap();
        let (model, bookings) = (providers.model(), providers.bookings());
        let shop = format!(
            "[programs]\nassistant = \"assistant.js\"\n\n\
             [tools.claude]\naddress = \"{model}\"\nsending = \"repeat\"\nprice = {{ each = \"0.0125\" }}\n\n\
             [tools.bookings]\naddress = \"{bookings}\"\nprice = {{ each = \"0.0125\" }}\n"
        );
        fs::write(self.path("shop.toml"), shop).unwrap();
    }

    /// The id of what waits for a person, from the command that `stuck` proposes.
    pub(crate) fn proposed(&self, command: &str) -> String {
        let text = self.run_until("stuck", &format!("colossal {command} "));
        let lines = text.lines().map(str::trim);
        let command = format!("colossal {command} ");
        let mut lines = lines.filter_map(|line| line.strip_prefix(&command));
        let words = lines.next().unwrap();
        words.split_whitespace().next().unwrap().to_owned()
    }

    /// Where machines hear each other, from this port on.
    pub(crate) fn first_port(&self) -> u16 {
        self.ports.first()
    }

    /// The port of a machine's door.
    pub(crate) fn door(&self, machine: u16) -> u16 {
        self.ports.first_door() + machine - 1
    }

    /// Makes a cluster of one machine, whose door has a port of its own.
    pub(crate) fn init(&self, name: &str) {
        self.run(&format!("init {name}")).good();
        self.move_doors(name, 1);
    }

    /// The same for three. Their directories are in this one.
    pub(crate) fn init_three(&self, name: &str) {
        let machines = Ports::addresses(self.first_port(), 3).replace('\n', ",");
        self.run(&format!("init {name} --machines {machines}"))
            .good();
        self.move_doors(name, 3);
    }

    /// `init` gives every first machine the same port, and tests run beside each other.
    pub(crate) fn move_doors(&self, name: &str, count: u16) {
        let known = self.path(".config/colossal/clusters.toml");
        for machine in 1..=count {
            let (old, new) = (7399 + machine, self.door(machine));
            let old = format!("127.0.0.1:{old}");
            let new = format!("127.0.0.1:{new}");
            let settings = if count == 1 {
                self.path(name)
            } else {
                self.path(name).join(machine.to_string())
            };
            change(&settings.join("colossal.toml"), &old, &new);
            change(&known, &old, &new);
        }
    }

    /// Starts the machine of this directory, and returns once it answers.
    pub(crate) fn serve(&mut self, directory: &str) {
        self.begin(directory);
        self.wait_for(directory, "Ready.");
    }

    pub(crate) fn begin(&mut self, directory: &str) {
        let log = File::create(self.log(directory)).unwrap();
        let lines = File::create(self.path("lines.log")).unwrap();
        let mut serve = self.colossal(&["serve", directory]);
        // Its workers belong to it.
        serve.process_group(0);
        let serve = serve.stdout(lines).stderr(log).spawn();
        self.machines.insert(directory.to_owned(), serve.unwrap());
    }

    /// Waits until a machine says this.
    pub(crate) fn wait_for(&mut self, directory: &str, words: &str) {
        let end = Instant::now() + PATIENCE;
        loop {
            let said = self.said(directory);
            if said.contains(words) {
                return;
            }
            let ended = self.machines.get_mut(directory).unwrap().try_wait();
            assert_eq!(ended.unwrap(), None, "{directory} ended: {said}");
            assert!(Instant::now() < end, "{directory} only said {said}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// What programs have logged, once this is among it.
    pub(crate) fn lines_until(&self, is_it: impl Fn(&Value) -> bool) -> Vec<Value> {
        let end = Instant::now() + PATIENCE;
        loop {
            let text = fs::read_to_string(self.path("lines.log")).unwrap();
            // The last one may be half there.
            let whole = text.rfind('\n').map_or("", |end| &text[..end]);
            let lines: Vec<Value> = whole
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            if lines.iter().any(&is_it) {
                return lines;
            }
            assert!(Instant::now() < end, "only this was logged: {text}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// All that a machine has said so far.
    pub(crate) fn said(&self, directory: &str) -> String {
        fs::read_to_string(self.log(directory)).unwrap()
    }

    fn log(&self, directory: &str) -> PathBuf {
        self.path(&format!("{}.log", directory.replace('/', "-")))
    }

    /// Sends a signal to a machine and all that it started, as Ctrl-C at a terminal does.
    pub(crate) fn signal(&self, directory: &str, signal: Signal) {
        let group = Pid::from_child(&self.machines[directory]);
        kill_process_group(group, signal).unwrap();
    }

    /// Waits until a machine has ended by itself. Returns its exit code, if it wasn't killed.
    pub(crate) fn see_off(&mut self, directory: &str) -> Option<i32> {
        let mut machine = self.machines.remove(directory).unwrap();
        let end = Instant::now() + PATIENCE;
        while machine.try_wait().unwrap().is_none() && Instant::now() < end {
            thread::sleep(Duration::from_millis(5));
        }
        self::end(&mut machine);
        machine.wait().unwrap().code()
    }

    pub(crate) fn kill(&mut self, directory: &str) {
        end(&mut self.machines.remove(directory).unwrap());
    }

    /// Runs this until what it prints has these words.
    pub(crate) fn run_until(&self, line: &str, words: &str) -> String {
        let end = Instant::now() + PATIENCE;
        loop {
            let outcome = self.run(line);
            if outcome.out.contains(words) {
                return outcome.good();
            }
            assert!(
                Instant::now() < end,
                "{line} never says {words}: {outcome:?}"
            );
            thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Outcome {
    pub(crate) fn of(command: &mut Command) -> Self {
        let command = command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let child = command.process_group(0).spawn().unwrap();
        let group = Pid::from_child(&child);
        // One that never ends would hold up all tests.
        let (is_over, wait) = channel::<()>();
        let watch = thread::spawn(move || {
            if wait.recv_timeout(PATIENCE) == Err(RecvTimeoutError::Timeout) {
                let _ = kill_process_group(group, Signal::KILL);
            }
        });
        let output = child.wait_with_output().unwrap();
        drop(is_over);
        watch.join().unwrap();
        Self {
            code: output.status.code().unwrap_or(-1),
            out: String::from_utf8(output.stdout).unwrap(),
            error: String::from_utf8(output.stderr).unwrap(),
        }
    }
}

fn end(machine: &mut Child) {
    // macOS doesn't end the workers with it.
    let _ = kill_process_group(Pid::from_child(machine), Signal::KILL);
    machine.wait().unwrap();
}

impl Drop for Home {
    fn drop(&mut self) {
        for (directory, machine) in &mut self.machines {
            end(machine);
            if thread::panicking() {
                let said = self
                    .folder
                    .path()
                    .join(directory.replace('/', "-") + ".log");
                let said = fs::read_to_string(said).unwrap_or_default();
                eprintln!("{directory} said:\n{said}");
            }
        }
    }
}

/// A program that anyone can run.
pub(crate) fn write_program(file: &Path, text: &str) {
    fs::write(file, text).unwrap();
    fs::set_permissions(file, Permissions::from_mode(0o755)).unwrap();
}

pub(crate) fn words(line: &str) -> Vec<&str> {
    let parts = line.split('"').enumerate();
    let words = parts.flat_map(|(index, part)| {
        let is_quoted = index % 2 == 1;
        let whole = is_quoted.then_some(part);
        let split = (!is_quoted).then(|| part.split_whitespace());
        whole.into_iter().chain(split.into_iter().flatten())
    });
    words.collect()
}

/// Replaces all of these words in a file.
pub(crate) fn change(file: &Path, old: &str, new: &str) {
    let text = fs::read_to_string(file).unwrap();
    assert!(text.contains(old), "{} has no {old}", file.display());
    fs::write(file, text.replace(old, new)).unwrap();
}
