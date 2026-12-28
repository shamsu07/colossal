//! Which system calls a locked-down process may still make.

use std::collections::BTreeMap;
use std::{env, io};

use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
    SeccompRule, sock_filter,
};

use crate::Sandbox;

/// The calls with their rules, one of which has to match. A call without any always does.
type Calls = BTreeMap<libc::c_long, Vec<SeccompRule>>;

const STDIN: libc::c_int = 0;
const STDERR: libc::c_int = 2;
/// The steps of a filter, as `linux/bpf_common.h` numbers them: 32 bits from a place in what it sees, a
/// jump over the next step unless one of these bits is set, and the end.
const LOAD: u16 = 0x20;
const JUMP_IF_ANY_BIT: u16 = 0x45;
const RETURN: u16 = 0x06;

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
            let mut calls = outside(sockets)?;
            calls.extend(escaping()?);
            // It may bind a socket, as some C libraries do to look up a name. That lets nobody in.
            calls.extend(always([
                libc::SYS_listen,
                libc::SYS_accept,
                libc::SYS_accept4,
            ]));
            deny_others_too(calls)
        }
        Sandbox::Door => {
            let mut calls = outside(Vec::new())?;
            calls.extend(escaping()?);
            calls.extend(connecting()?);
            deny_others_too(calls)
        }
    }
}

/// Calls that begin a connection, or could give a socket another place. A connection that has ended
/// can be made again to anywhere, also by sending to an address.
fn connecting() -> io::Result<Calls> {
    let mut calls = always([
        libc::SYS_connect,
        libc::SYS_bind,
        libc::SYS_listen,
        libc::SYS_sendmsg,
        libc::SYS_sendmmsg,
    ]);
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
    let mut calls = always([
        libc::SYS_brk,
        libc::SYS_exit_group,
        libc::SYS_mremap,
        libc::SYS_munmap,
        libc::SYS_rt_sigreturn,
        libc::SYS_sigaltstack,
    ]);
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
    let mut denied = always([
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
    ]);
    // The C library reads the process's own limits as those of process 0.
    let another = compare(0, SeccompCmpOp::Ne, 0)?;
    denied.insert(libc::SYS_prlimit64, rule(vec![another])?);
    denied.insert(libc::SYS_socket, sockets);
    Ok(denied)
}

/// Calls that start another program, look into another process, or reach the parts of the kernel through
/// which most of those got out who ever got out of a sandbox. No gateway and no door needs any.
fn escaping() -> io::Result<Calls> {
    const NAMESPACES: [libc::c_int; 7] = [
        libc::CLONE_NEWNS,
        libc::CLONE_NEWCGROUP,
        libc::CLONE_NEWUTS,
        libc::CLONE_NEWIPC,
        libc::CLONE_NEWUSER,
        libc::CLONE_NEWPID,
        libc::CLONE_NEWNET,
    ];
    let mut denied = always([
        libc::SYS_unshare,
        libc::SYS_setns,
        libc::SYS_execve,
        libc::SYS_execveat,
        libc::SYS_memfd_create,
        libc::SYS_ptrace,
        libc::SYS_process_vm_readv,
        libc::SYS_process_vm_writev,
        libc::SYS_bpf,
        libc::SYS_perf_event_open,
        libc::SYS_userfaultfd,
        libc::SYS_add_key,
        libc::SYS_request_key,
        libc::SYS_keyctl,
    ]);
    // Threads are made with it too.
    let mut clone = Vec::new();
    for flag in NAMESPACES {
        let bit = SeccompCmpOp::MaskedEq(flag.cast_unsigned().into());
        clone.extend(rule(vec![compare(0, bit, flag)?])?);
    }
    denied.insert(libc::SYS_clone, clone);
    Ok(denied)
}

/// Denies these calls, and all others that could stand for them.
fn deny_others_too(calls: Calls) -> io::Result<()> {
    deny(calls, libc::EPERM)?;
    // Its flags are in memory, where no filter sees them. The C library then uses the older one.
    deny(always([libc::SYS_clone3]), libc::ENOSYS)?;
    deny_x32()
}

/// A kernel for x86-64 may know its calls under a second number each, with this bit, which isn't on any
/// list here.
fn deny_x32() -> io::Result<()> {
    const X32: u32 = 1 << 30;
    let step = |code, jf, k| sock_filter { code, jt: 0, jf, k };
    let program = [
        // The number of the call is at the start of what a filter sees.
        step(LOAD, 0, 0),
        step(JUMP_IF_ANY_BIT, 1, X32),
        step(
            RETURN,
            0,
            SeccompAction::Errno(libc::EPERM.cast_unsigned()).into(),
        ),
        step(RETURN, 0, SeccompAction::Allow.into()),
    ];
    seccompiler::apply_filter(&program).map_err(io::Error::other)
}

/// Whatever their arguments are.
fn always<const COUNT: usize>(calls: [libc::c_long; COUNT]) -> Calls {
    calls.map(|call| (call, Vec::new())).into()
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
