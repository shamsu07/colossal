//! The machines of a cluster as the test sees them: programs that it starts, freezes and kills.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::net::TcpListener;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};
use std::{process, thread};

use rustix::process::{Pid, Signal, kill_process};
use tempfile::TempDir;

use super::wire::{self, Order, Report};
use super::{keys, machine};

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
}

struct Running {
    process: Child,
    orders: UnixStream,
    is_frozen: bool,
}

/// A port that nothing uses. It is below those that a system gives to connections, or one of them
/// could take it while its machine is down.
fn free_port() -> u16 {
    static TAKEN: AtomicU32 = AtomicU32::new(0);
    loop {
        let next = process::id() * 100 + TAKEN.fetch_add(1, Ordering::Relaxed);
        let port = 20_000 + u16::try_from(next % 12_000).unwrap();
        if TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
}

impl Machines {
    /// Starts so many machines, which know nothing yet.
    pub(crate) fn start(count: u16) -> Self {
        let root = tempfile::tempdir().unwrap();
        if count > 1 {
            keys::certify(root.path(), count);
        }
        let lines = (0..count).map(|_| format!("127.0.0.1:{}\n", free_port()));
        fs::write(machine::addresses(root.path()), lines.collect::<String>()).unwrap();
        let (sender, reports) = channel();
        let mut machines = Self {
            root,
            count,
            running: BTreeMap::new(),
            reports,
            sender,
            questions: 0,
        };
        for id in machines.all() {
            fs::create_dir(machine::data(machines.root.path(), id)).unwrap();
            machines.begin(id);
        }
        machines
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
            .args([machine::TEST, "--exact", "--ignored", "--nocapture"])
            .env(machine::ROOT, root)
            .env(machine::MACHINE, id.to_string())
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

    pub(crate) fn is_running(&self, id: u16) -> bool {
        self.running.contains_key(&id)
    }

    pub(crate) fn is_frozen(&self, id: u16) -> bool {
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
        for running in self.running.values_mut() {
            let _ = running.process.kill();
            let _ = running.process.wait();
        }
        if thread::panicking() {
            for id in self.all() {
                let log = fs::read_to_string(self.log(id)).unwrap_or_default();
                eprintln!("machine {id} said:\n{log}");
            }
        }
    }
}
