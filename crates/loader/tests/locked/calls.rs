//! System calls that no gateway and no door may make. Their arguments make no sense, so that the kernel
//! refuses them for those. A lock refuses them with another error, before anyone looks at those.

use std::net::UdpSocket;
use std::process::Command;
use std::{env, io, thread};

use colossal_lock::{Sandbox, lock_down};
use libc::{c_int, c_long};

/// The argument that tells this program to make them.
pub(crate) const NAME: &str = "calls";

/// What the kernel never has here: a process, a file or a place in memory.
const NOTHING: c_long = -1;
/// Not without sharing the memory as well, which the kernel says before it looks at anything else.
const NO_THREAD: c_int = libc::CLONE_SIGHAND;
const X32: c_long = 1 << 30;

/// With the first argument, and with the error of the lock.
const CALLS: [(&str, c_long, c_long, c_int); 23] = [
    ("unshare", libc::SYS_unshare, 1, libc::EPERM),
    ("setns", libc::SYS_setns, NOTHING, libc::EPERM),
    ("execve", libc::SYS_execve, NOTHING, libc::EPERM),
    ("execveat", libc::SYS_execveat, NOTHING, libc::EPERM),
    ("memfd_create", libc::SYS_memfd_create, NOTHING, libc::EPERM),
    ("ptrace", libc::SYS_ptrace, NOTHING, libc::EPERM),
    (
        "process_vm_readv",
        libc::SYS_process_vm_readv,
        NOTHING,
        libc::EPERM,
    ),
    (
        "process_vm_writev",
        libc::SYS_process_vm_writev,
        NOTHING,
        libc::EPERM,
    ),
    ("bpf", libc::SYS_bpf, NOTHING, libc::EPERM),
    (
        "perf_event_open",
        libc::SYS_perf_event_open,
        NOTHING,
        libc::EPERM,
    ),
    ("userfaultfd", libc::SYS_userfaultfd, NOTHING, libc::EPERM),
    ("add_key", libc::SYS_add_key, NOTHING, libc::EPERM),
    ("request_key", libc::SYS_request_key, NOTHING, libc::EPERM),
    ("keyctl", libc::SYS_keyctl, NOTHING, libc::EPERM),
    ("clone3", libc::SYS_clone3, NOTHING, libc::ENOSYS),
    (
        "clone with mounts",
        libc::SYS_clone,
        with(libc::CLONE_NEWNS),
        libc::EPERM,
    ),
    (
        "clone with control groups",
        libc::SYS_clone,
        with(libc::CLONE_NEWCGROUP),
        libc::EPERM,
    ),
    (
        "clone with a host name",
        libc::SYS_clone,
        with(libc::CLONE_NEWUTS),
        libc::EPERM,
    ),
    (
        "clone with shared memory",
        libc::SYS_clone,
        with(libc::CLONE_NEWIPC),
        libc::EPERM,
    ),
    (
        "clone with users",
        libc::SYS_clone,
        with(libc::CLONE_NEWUSER),
        libc::EPERM,
    ),
    (
        "clone with processes",
        libc::SYS_clone,
        with(libc::CLONE_NEWPID),
        libc::EPERM,
    ),
    (
        "clone with a network",
        libc::SYS_clone,
        with(libc::CLONE_NEWNET),
        libc::EPERM,
    ),
    // Where the kernel doesn't know these numbers, it says so.
    ("x32", X32 | libc::SYS_close, NOTHING, libc::EPERM),
];

const fn with(namespace: c_int) -> c_long {
    (namespace | NO_THREAD) as c_long
}

/// Makes all of them, and what looks like one of them and is needed.
pub(crate) fn check(lock: &str) {
    let sandbox = match lock {
        "gateway" => Some(Sandbox::Gateway),
        "door" => Some(Sandbox::Door),
        _ => None,
    };
    if let Some(sandbox) = sandbox {
        lock_down(sandbox).unwrap();
    }
    for (name, number, first, refusal) in CALLS {
        // SAFETY: none of these arguments is a place in memory that the kernel could write to, and it
        // makes no process or thread of them.
        #[expect(unsafe_code, reason = "no library makes calls that make no sense")]
        let result = unsafe { libc::syscall(number, first, NOTHING, NOTHING, NOTHING, NOTHING) };
        let error = io::Error::last_os_error();
        assert_eq!(result, -1, "{name}");
        let is_refused = error.raw_os_error() == Some(refusal);
        assert_eq!(is_refused, sandbox.is_some(), "{name}, {lock}: {error}");
    }
    thread::spawn(|| ()).join().unwrap();
    // As musl does to look up a name.
    let can_bind = UdpSocket::bind(("0.0.0.0", 0)).is_ok();
    assert_eq!(can_bind, lock != "door", "bind, {lock}");
}

pub(crate) fn run_all() {
    for lock in ["free", "gateway", "door"] {
        let status = Command::new(env::current_exe().unwrap())
            .args([NAME, lock])
            .status()
            .unwrap();
        assert!(status.success(), "calls, {lock}: {status}");
        println!("test calls, {lock} ... ok");
    }
}
