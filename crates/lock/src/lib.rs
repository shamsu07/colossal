//! Locking a process down, so that code that takes it over gets no more than the process holds:
//! for a worker, its connection to the node and its own memory; for a gateway, also its one
//! tenant's credentials and the network; for a door, also the connections that people make to it.
//!
//! On Linux, Landlock denies every file access but, for a gateway, reading what name resolution
//! needs, and tracing any process outside the sandbox. Seccomp then decides which system calls are
//! left. A process that runs the engine has a list of those that it may make, and dies at any
//! other. The others have a list of what is denied: creating `io_uring` rings, whose operations
//! would get past seccomp, acting on another process, and sockets, of which a gateway may have IP
//! ones that connect out. A door has its socket before, and may do nothing with one that begins a
//! connection. A gateway and a door also can't start programs, make namespaces, or call the parts of
//! the kernel in which most ways out of a sandbox were found, such as BPF. The process also asks the
//! kernel to flush what the CPU remembers when it switches between tenants, where the CPU needs that.
//!
//! On macOS, which is for development, the process starts itself again under `sandbox-exec`, with a
//! profile that denies all but starting it, for a gateway, connecting out over IP and asking the
//! system's resolver, and for a door, taking connections. A process that can't lock down doesn't run.

use std::io;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "linux")]
use linux as system;
#[cfg(target_os = "macos")]
use macos as system;

/// What a locked-down process may still do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sandbox {
    /// Nothing beyond its pipes.
    Worker,
    /// Only what running the engine takes, once the engine's code is mapped: speaking over its
    /// stdin, mapping the file at its stderr, and using so many bytes of memory. On Linux it can't
    /// make new machine code, leaves no core dump, and ends when the thread that started it does.
    Engine { memory: u64 },
    /// Also connect out, and resolve names to do so.
    Gateway,
    /// Also take connections at a socket that it has. It can't make another, or connect out with one.
    Door,
}

/// Locks this process down. Call it before reading any untrusted input, and while the process has
/// only one thread: the others would stay as they are.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn lock_down(sandbox: Sandbox) -> io::Result<()> {
    system::lock_down(sandbox)
}

/// Locks this process down. Call it before reading any untrusted input.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn lock_down(_: Sandbox) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "sandboxes on this platform are not supported yet",
    ))
}
