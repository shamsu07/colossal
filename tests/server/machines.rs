//! The machines of a cluster as the test sees them: programs that it starts, freezes and kills.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::net::TcpListener;
use std::os::unix::fs::symlink;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};
use std::{process, thread};

use rustix::process::{Pid, Signal, kill_process, kill_process_group};
use tempfile::TempDir;

use super::wire::{self, Order, Report};
use super::{keys, machine};

/// Its programs are what their steps come to.
const ENGINE: &str = include_str!("../../crates/steps/tests/steps/engine.wat");
/// How long a test gives a machine for anything that isn't about time.
pub(crate) const PATIENCE: Duration = Duration::from_secs(60);

pub(crate) struct Machines {
    root: TempDir,
    count: u16,
    running: BTreeMap<u16, Running>,
    reports: Receiver<(u16, Report)>,
    /// For the threads that listen to the machines.
    sender: Sender<(u16, Report)>,
    questions: u64,
    _ports: Ports,
}

/// What a machine starts.
#[derive(Clone, Copy)]
pub(crate) enum Child {
    Worker,
    Gateway,
}

impl Child {
    /// What its arguments look like.
    fn pattern(self) -> &'static str {
        match self {
            Self::Worker => " [0-9]+$",
            Self::Gateway => "--answers=",
        }
    }
}

struct Running {
    process: process::Child,
    orders: UnixStream,
    is_frozen: bool,
}

/// Ports that no other test takes as long as this is there, even while the machines are down.
struct Ports {
    first: u16,
    _lock: File,
}

impl Ports {
    /// The most machines of a test.
    const COUNT: u16 = 10;

    /// They are below those that a system gives to connections, or one of them could take a port
    /// while its machine is down.
    fn new() -> Self {
        let locks = std::env::temp_dir().join("colossal-test-ports");
        fs::create_dir_all(&locks).unwrap();
        for first in (20_000..32_000).step_by(usize::from(Self::COUNT)) {
            let lock = File::create(locks.join(first.to_string())).unwrap();
            let is_free = |port| TcpListener::bind(("127.0.0.1", port)).is_ok();
            // Something that is no test may listen there too.
            if lock.try_lock().is_ok() && (first..first + Self::COUNT).all(is_free) {
                return Self { first, _lock: lock };
            }
        }
        panic!("no ports are left");
    }

    /// The addresses of so many machines, one to a line.
    fn addresses(&self, count: u16) -> String {
        assert!(count <= Self::COUNT);
        let ports = self.first..self.first + count;
        let lines: Vec<_> = ports.map(|port| format!("127.0.0.1:{port}")).collect();
        lines.join("\n")
    }
}

impl Machines {
    /// Starts so many machines, which know nothing yet, with an engine that is made up.
    pub(crate) fn start(count: u16) -> Self {
        Self::with_engine(count, &wat::parse_str(ENGINE).unwrap(), "an adapter")
    }

    pub(crate) fn with_engine(count: u16, module: &[u8], adapter: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        fs::write(machine::module(root.path()), module).unwrap();
        fs::write(machine::adapter(root.path()), adapter).unwrap();
        if count > 1 {
            keys::certify(root.path(), count);
        }
        let ports = Ports::new();
        fs::write(machine::seal(root.path()), [7; 32]).unwrap();
        fs::write(machine::addresses(root.path()), ports.addresses(count)).unwrap();
        let (sender, reports) = channel();
        let mut machines = Self {
            root,
            count,
            running: BTreeMap::new(),
            reports,
            sender,
            questions: 0,
            _ports: ports,
        };
        machines.allow_workers();
        machines.allow_gateways();
        for id in machines.all() {
            fs::create_dir(machine::data(machines.root.path(), id)).unwrap();
            machines.begin(id);
        }
        machines
    }

    /// From now on machines find the program of a gateway.
    pub(crate) fn allow_gateways(&self) {
        let program = std::env::current_exe().unwrap();
        symlink(program, machine::gateway(self.root.path())).unwrap();
    }

    pub(crate) fn forbid_gateways(&self) {
        fs::remove_file(machine::gateway(self.root.path())).unwrap();
    }

    /// The directory of a machine.
    pub(crate) fn data(&self, id: u16) -> PathBuf {
        machine::data(self.root.path(), id)
    }

    /// From now on machines find the program of a worker.
    pub(crate) fn allow_workers(&self) {
        let program = std::env::current_exe().unwrap();
        symlink(program, machine::worker(self.root.path())).unwrap();
    }

    pub(crate) fn forbid_workers(&self) {
        fs::remove_file(machine::worker(self.root.path())).unwrap();
    }

    pub(crate) fn all(&self) -> impl Iterator<Item = u16> + use<> {
        1..=self.count
    }

    /// Starts a machine, for the first time or with what it had when it died.
    pub(crate) fn begin(&mut self, id: u16) {
        let root = self.root.path();
        let path = machine::socket(root, id);
        let _ = fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        let command = command
            .arg(machine::ROLE)
            .arg(root)
            .arg(id.to_string())
            // Its workers belong to it.
            .process_group(0)
            .stdout(Stdio::null())
            .stderr(
                File::options()
                    .create(true)
                    .append(true)
                    .open(self.log(id))
                    .unwrap(),
            );
        let mut process = command.spawn().unwrap();

        let start = Instant::now();
        let orders = loop {
            if let Ok((orders, _)) = listener.accept() {
                break orders;
            }
            assert_eq!(process.try_wait().unwrap(), None, "machine {id} ended");
            assert!(start.elapsed() < PATIENCE, "machine {id} doesn't start");
            thread::sleep(Duration::from_millis(1));
        };
        orders.set_nonblocking(false).unwrap();
        let mut socket = orders.try_clone().unwrap();
        let sender = self.sender.clone();
        thread::spawn(move || {
            while let Ok(report) = wire::receive(&mut socket)
                && sender.send((id, report)).is_ok()
            {}
        });
        let running = Running {
            process,
            orders,
            is_frozen: false,
        };
        self.running.insert(id, running);
    }

    fn log(&self, id: u16) -> PathBuf {
        self.root.path().join(format!("{id}.log"))
    }

    /// Ends a machine's program at once, wherever it is.
    pub(crate) fn kill(&mut self, id: u16) {
        let mut running = self.running.remove(&id).unwrap();
        running.process.kill().unwrap();
        running.process.wait().unwrap();
        // macOS doesn't end the workers with it. Usually there are none left.
        let _ = kill_process_group(Pid::from_child(&running.process), Signal::KILL);
    }

    /// Ends one of a machine's workers or gateways, if it has any.
    pub(crate) fn kill_child(&mut self, id: u16, child: Child) -> bool {
        // It may have ended by itself meanwhile.
        let end = |child| kill_process(child, Signal::KILL).is_ok();
        self.child(id, child).is_some_and(end)
    }

    pub(crate) fn has_child(&self, id: u16, child: Child) -> bool {
        self.child(id, child).is_some()
    }

    fn child(&self, id: u16, child: Child) -> Option<Pid> {
        let machine = self.running[&id].process.id().to_string();
        let mut children = Command::new("pgrep");
        let children = children.args(["-P", &machine, "-f", "--", child.pattern()]);
        let children = String::from_utf8(children.output().unwrap().stdout).unwrap();
        Pid::from_raw(children.lines().last()?.parse().unwrap())
    }

    /// Lets a machine go on that is frozen or dead.
    pub(crate) fn repair(&mut self, id: u16) {
        if self.is_frozen(id) {
            self.freeze(id, false);
        } else if !self.running.contains_key(&id) {
            self.begin(id);
        }
    }

    /// Stops a machine as if its power management had put it to sleep, or lets it go on.
    pub(crate) fn freeze(&mut self, id: u16, is_frozen: bool) {
        let running = self.running.get_mut(&id).unwrap();
        let signal = if is_frozen {
            Signal::STOP
        } else {
            Signal::CONT
        };
        kill_process(Pid::from_child(&running.process), signal).unwrap();
        running.is_frozen = is_frozen;
    }

    fn is_frozen(&self, id: u16) -> bool {
        self.running.get(&id).is_some_and(|it| it.is_frozen)
    }

    /// Those that can hear an order now.
    pub(crate) fn awake(&self) -> Vec<u16> {
        let awake = self.running.iter().filter(|(_, it)| !it.is_frozen);
        awake.map(|(id, _)| *id).collect()
    }

    /// A number for an order that no request has.
    pub(crate) fn next_question(&mut self) -> u64 {
        self.questions += 1;
        u64::MAX - self.questions
    }

    /// A machine that has died doesn't hear it.
    pub(crate) fn tell(&mut self, id: u16, order: &Order) {
        if let Some(running) = self.running.get_mut(&id) {
            let _ = wire::send(&mut running.orders, order);
        }
    }

    /// The next word of any machine, if one comes within this time. None of them may have ended by
    /// itself.
    pub(crate) fn hear(&mut self, within: Duration) -> Option<(u16, Report)> {
        let report = self.reports.recv_timeout(within).ok();
        for (id, running) in &mut self.running {
            assert_eq!(running.process.try_wait().unwrap(), None, "{id} ended");
        }
        report
    }
}

impl Drop for Machines {
    fn drop(&mut self) {
        for id in self.all() {
            if self.running.contains_key(&id) {
                self.kill(id);
            }
        }
        if thread::panicking() {
            // Whoever looks for the reason needs the logs of what was agreed on.
            self.root.disable_cleanup(true);
            eprintln!("the machines' data is in {}", self.root.path().display());
            for id in self.all() {
                let log = fs::read_to_string(self.log(id)).unwrap_or_default();
                eprintln!("machine {id} said:\n{log}");
            }
        }
    }
}
