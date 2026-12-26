//! Which system calls a locked-down process may still make.

use std::collections::BTreeMap;
use std::{env, io};

use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
    SeccompRule,
};

use crate::Sandbox;

/// The calls with their rules, one of which has to match. A call without any always does.
type Calls = BTreeMap<libc::c_long, Vec<SeccompRule>>;

const STDIN: libc::c_int = 0;
const STDERR: libc::c_int = 2;
const WRITABLE: libc::c_int = libc::PROT_READ | libc::PROT_WRITE;

pub(super) fn apply(sandbox: Sandbox) -> io::Result<()> {
    match sandbox {
        Sandbox::Engine { .. } => {
            // The C library asks to move large pieces of memory, and copies them where it can't. The
            // stack could be moved as well, and what it becomes counts towards no limit.
            let moves = [(libc::SYS_mremap, Vec::new())].into();
            deny(moves, libc::ENOMEM)?;
            // To end the process at once also ends whatever took it over.
            install(engine()?, SeccompAction::KillProcess, SeccompAction::Allow)
        }
        Sandbox::Worker => deny(outside(Vec::new())?, libc::EPERM),
        Sandbox::Gateway => {
            let sockets = rule(vec![
                compare(0, SeccompCmpOp::Ne, libc::AF_INET)?,
                compare(0, SeccompCmpOp::Ne, libc::AF_INET6)?,
            ])?;
            deny(outside(sockets)?, libc::EPERM)
        }
        Sandbox::Door => {
            let mut calls = outside(Vec::new())?;
            calls.extend(connecting()?);
            deny(calls, libc::EPERM)
        }
    }
}

/// Calls that begin a connection, or could give a socket another place. A connection that has ended
/// can be made again to anywhere, also by sending to an address.
fn connecting() -> io::Result<Calls> {
    let mut calls: Calls = [
        libc::SYS_connect,
        libc::SYS_bind,
        libc::SYS_listen,
        libc::SYS_sendmsg,
        libc::SYS_sendmmsg,
    ]
    .map(|call| (call, Vec::new()))
    .into();
    let address = SeccompCondition::new(4, SeccompCmpArgLen::Qword, SeccompCmpOp::Ne, 0);
    calls.insert(
        libc::SYS_sendto,
        rule(vec![address.map_err(io::Error::other)?])?,
    );
    Ok(calls)
}

/// Lets these calls fail with an error, and allows all others that no other filter keeps back.
fn deny(calls: Calls, error: libc::c_int) -> io::Result<()> {
    let refuse = SeccompAction::Errno(error.cast_unsigned());
    install(calls, SeccompAction::Allow, refuse)
}

fn install(calls: Calls, others: SeccompAction, matching: SeccompAction) -> io::Result<()> {
    let arch = env::consts::ARCH.try_into().map_err(io::Error::other)?;
    let filter = SeccompFilter::new(calls, others, matching, arch).map_err(io::Error::other)?;
    let filter = BpfProgram::try_from(filter).map_err(io::Error::other)?;
    seccompiler::apply_filter(&filter).map_err(io::Error::other)
}

/// All that a worker calls once it is locked down. It has one thread, so it never waits for a lock.
/// `docs/linux-checks.md` says how to find these calls.
///
/// The limit on memory counts what the process may write to, unless it is shared or a stack. So it
/// can't make either, nor give up writing to what it has filled, which would no longer count.
fn engine() -> io::Result<Calls> {
    let mut calls: Calls = [
        libc::SYS_brk,
        libc::SYS_exit_group,
        libc::SYS_mremap,
        libc::SYS_munmap,
        libc::SYS_rt_sigreturn,
        libc::SYS_sigaltstack,
    ]
    .map(|call| (call, Vec::new()))
    .into();
    calls.insert(libc::SYS_read, on(STDIN)?);
    calls.insert(libc::SYS_write, on(STDIN)?);
    let empty = rule(vec![
        compare(2, only(WRITABLE), 0)?,
        compare(
            3,
            only(libc::MAP_NORESERVE),
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
        )?,
    ])?;
    let writable = || compare(2, SeccompCmpOp::Eq, WRITABLE);
    let start = rule(vec![
        writable()?,
        compare(3, SeccompCmpOp::Eq, libc::MAP_PRIVATE | libc::MAP_FIXED)?,
        compare(4, SeccompCmpOp::Eq, STDERR)?,
    ])?;
    calls.insert(libc::SYS_mmap, [empty, start].concat());
    calls.insert(libc::SYS_mprotect, rule(vec![writable()?])?);
    Ok(calls)
}

fn on(file: libc::c_int) -> io::Result<Vec<SeccompRule>> {
    rule(vec![compare(0, SeccompCmpOp::Eq, file)?])
}

/// Calls that reach outside of the process. `sockets` says which of those: all if there is no rule.
fn outside(sockets: Vec<SeccompRule>) -> io::Result<Calls> {
    let mut denied: Calls = [
        libc::SYS_io_uring_setup,
        libc::SYS_kill,
        libc::SYS_tkill,
        libc::SYS_tgkill,
        libc::SYS_rt_sigqueueinfo,
        libc::SYS_rt_tgsigqueueinfo,
        libc::SYS_pidfd_open,
        libc::SYS_setpriority,
        libc::SYS_ioprio_set,
        libc::SYS_sched_setaffinity,
        libc::SYS_sched_setattr,
        libc::SYS_sched_setparam,
        libc::SYS_sched_setscheduler,
    ]
    .map(|call| (call, Vec::new()))
    .into();
    // The C library reads the process's own limits as those of process 0.
    let another = compare(0, SeccompCmpOp::Ne, 0)?;
    denied.insert(libc::SYS_prlimit64, rule(vec![another])?);
    denied.insert(libc::SYS_socket, sockets);
    Ok(denied)
}

fn rule(conditions: Vec<SeccompCondition>) -> io::Result<Vec<SeccompRule>> {
    Ok(vec![
        SeccompRule::new(conditions).map_err(io::Error::other)?,
    ])
}

/// Equal, whatever these bits are.
fn only(bits: libc::c_int) -> SeccompCmpOp {
    SeccompCmpOp::MaskedEq((!bits).cast_unsigned().into())
}

fn compare(argument: u8, how: SeccompCmpOp, value: libc::c_int) -> io::Result<SeccompCondition> {
    let value = value.cast_unsigned().into();
    SeccompCondition::new(argument, SeccompCmpArgLen::Dword, how, value).map_err(io::Error::other)
}
