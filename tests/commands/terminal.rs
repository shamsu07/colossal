//! A person at a terminal, who sees what is printed and types.

use std::fs::{File, OpenOptions};
use std::io::{Read as _, Write as _};
use std::os::unix::ffi::OsStringExt as _;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};

use crate::home::{Home, words};

const PATIENCE: Duration = Duration::from_secs(30);

pub(crate) struct Terminal {
    keys: File,
    seen: Receiver<Vec<u8>>,
    /// What was printed and not read yet.
    text: Vec<u8>,
    program: Child,
}

impl Terminal {
    pub(crate) fn new(home: &Home, line: &str) -> Self {
        Self::start(home.colossal(&words(line)))
    }

    pub(crate) fn start(mut command: Command) -> Self {
        let keys = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        grantpt(&keys).unwrap();
        unlockpt(&keys).unwrap();
        let name = ptsname(&keys, Vec::new()).unwrap().into_bytes();
        let name = std::ffi::OsString::from_vec(name);
        let screen = OpenOptions::new()
            .read(true)
            .write(true)
            .open(name)
            .unwrap();
        let end = || Stdio::from(screen.try_clone().unwrap());
        command.stdin(end()).stdout(end()).stderr(end());
        let program = command.spawn().unwrap();
        let keys = File::from(keys);
        let (sender, seen) = channel();
        let mut reader = keys.try_clone().unwrap();
        thread::spawn(move || {
            let mut part = [0; 4096];
            // On Linux it is an error if the program has ended, and on a Mac nothing comes.
            while let Ok(count @ 1..) = reader.read(&mut part) {
                if sender.send(part[..count].to_vec()).is_err() {
                    return;
                }
            }
        });
        Self {
            keys,
            seen,
            text: Vec::new(),
            program,
        }
    }

    /// Waits until this is printed, and returns all until then.
    pub(crate) fn read_until(&mut self, words: &str) -> String {
        let end = Instant::now() + PATIENCE;
        loop {
            let text = String::from_utf8_lossy(&self.text).into_owned();
            if let Some(at) = text.find(words) {
                let at = at + words.len();
                self.text = text.as_bytes()[at..].to_vec();
                return text[..at].to_owned();
            }
            let left = end.saturating_duration_since(Instant::now());
            let part = self.seen.recv_timeout(left);
            self.text
                .extend(part.unwrap_or_else(|_| panic!("no {words:?} in {text:?}")));
        }
    }

    pub(crate) fn type_line(&mut self, line: &str) {
        self.keys.write_all(format!("{line}\n").as_bytes()).unwrap();
    }

    /// What Ctrl-C does.
    pub(crate) fn interrupt(&self) {
        kill_process(Pid::from_child(&self.program), Signal::INT).unwrap();
    }

    /// Waits until the program ends. Returns its exit code, and what wasn't read yet.
    pub(crate) fn end(mut self) -> (i32, String) {
        let end = Instant::now() + PATIENCE;
        let status = loop {
            if let Some(status) = self.program.try_wait().unwrap() {
                break status;
            }
            if Instant::now() > end {
                self.program.kill().unwrap();
            }
            thread::sleep(Duration::from_millis(5));
        };
        while let Ok(part) = self.seen.recv_timeout(Duration::from_millis(100)) {
            self.text.extend(part);
        }
        let text = String::from_utf8_lossy(&self.text).into_owned();
        (status.code().unwrap_or(-1), text)
    }
}
