//! The worker's program. Its stdin is the connection to the node, its stdout the engine's compiled
//! code, and its stderr the start that its programs begin from. It has no other output, so that
//! nothing a customer writes ends up in the node's.
//!
//! It keeps nothing between two tasks, and has cleaned up when it answers: the node stops it until
//! the next one.

use std::io;
use std::{env, process};

use colossal_loader::{Code, Start};
use colossal_lock::{Sandbox, lock_down};
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use rustix::stdio::{stderr, stdin, stdout};

use crate::engine::THREAD_STACK;
use crate::program::{Machine, Outside};
use crate::turn::{Turn, digest};
use crate::wire::{
    self, LOG_ROOM, MAX_REASON, MAX_REQUEST, MAX_START, Reply, Request, invalid, log_cost,
};

/// What a worker may need besides what its program adds to its start: that start, a request, an
/// outcome and its own. When a program becomes a start, its memory is free again before that is
/// sent.
const OVERHEAD: u64 = (MAX_START + MAX_REQUEST + (64 << 20)) as u64;

/// Runs this process as a worker, until the node closes the connection. Its one argument is the
/// memory that a program may have on top of its start, in bytes.
pub fn serve() -> io::Result<()> {
    let memory: u64 = env::args()
        .nth(1)
        .and_then(|memory| memory.parse().ok())
        .ok_or_else(|| invalid("a worker is told how much memory a program may have"))?;
    grow_stack()?;
    let code = Code::inherited(stdout().try_clone_to_owned()?)?;
    let machine = Machine::new(code).map_err(io::Error::other)?;
    // The lock keeps it from asking how large the file is.
    let start = Start::open(stderr())?;
    lock_down(Sandbox::Engine {
        memory: memory.saturating_add(OVERHEAD),
    })?;
    send(&Reply::Ready)?;
    let memory = usize::try_from(memory).map_err(io::Error::other)?;
    while let Some(request) = receive()? {
        let reply = match request {
            Request::Run(turn) => run(&machine, start, memory, &turn),
            Request::Load(scripts) => load(&machine, start, memory, &scripts),
            Request::State(_) => return Err(invalid("state that nobody asked for")),
        };
        send(&reply.unwrap_or_else(|error| Reply::Broke(reason(&error))))?;
    }
    Ok(())
}

/// A thread with a larger stack would do as well, but the node reads the time of a process from its
/// first thread. Linux looks at this limit when the stack grows, macOS when a program starts, which
/// it does once more in [`lock_down`].
fn grow_stack() -> io::Result<()> {
    let stack = Rlimit {
        current: Some(THREAD_STACK as u64),
        maximum: getrlimit(Resource::Stack).maximum,
    };
    Ok(setrlimit(Resource::Stack, stack)?)
}

/// The node, as a program sees it.
struct Node {
    /// How much the program may still log.
    log_room: usize,
}

impl Outside for Node {
    fn read(&mut self, what: &str) -> io::Result<Option<String>> {
        send(&Reply::Read(what.to_owned()))?;
        match receive()? {
            Some(Request::State(state)) => Ok(state),
            Some(Request::Run(_) | Request::Load(_)) => Err(invalid("a task inside another")),
            // The node is gone, or done with this worker.
            None => process::exit(0),
        }
    }

    fn log(&mut self, line: &str) -> io::Result<()> {
        let Some(left) = self.log_room.checked_sub(log_cost(line)) else {
            // Lines after one that was left out would mislead.
            self.log_room = 0;
            return Ok(());
        };
        self.log_room = left;
        send(&Reply::Log(line.to_owned()))
    }
}

fn run(
    machine: &Machine<Node>,
    start: Start<'_>,
    memory: usize,
    turn: &Turn,
) -> wasmtime_48::Result<Reply> {
    // The node has heard what the past logged.
    let mut program = machine.start(start, memory, Node { log_room: 0 })?;
    for (step, (input, expected)) in turn.past.iter().enumerate() {
        let outcomes = program.step(input)?;
        if digest(&outcomes) != *expected {
            return Ok(Reply::Diverged { step, outcomes });
        }
    }
    program.outside().log_room = LOG_ROOM;
    Ok(Reply::Ran(program.step(&turn.next)?))
}

fn load(
    machine: &Machine<Node>,
    start: Start<'_>,
    memory: usize,
    scripts: &[String],
) -> wasmtime_48::Result<Reply> {
    let node = Node { log_room: LOG_ROOM };
    let mut program = machine.start(start, memory, node)?;
    program.load(scripts)?;
    if program.memory().len() > MAX_START {
        return Err(invalid("a start of over 256 MB").into());
    }
    Ok(Reply::Loaded(program.memory().to_vec()))
}

/// What went wrong, without the engine's own functions that were running.
fn reason(error: &wasmtime_48::Error) -> String {
    let mut reason = error.root_cause().to_string();
    reason.truncate(reason.floor_char_boundary(MAX_REASON));
    reason
}

fn send(reply: &Reply) -> io::Result<()> {
    let frame = reply.encode();
    let mut rest = &frame[..];
    while !rest.is_empty() {
        let written = rustix::io::retry_on_intr(|| rustix::io::write(stdin(), rest))?;
        rest = &rest[written..];
    }
    Ok(())
}

fn receive() -> io::Result<Option<Request>> {
    wire::receive(|mut room| {
        while !room.is_empty() {
            let read = rustix::io::retry_on_intr(|| rustix::io::read(stdin(), &mut *room))?;
            if read == 0 {
                return Ok(false);
            }
            room = &mut room[read..];
        }
        Ok(true)
    })
}
