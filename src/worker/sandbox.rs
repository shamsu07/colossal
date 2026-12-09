//! Locking a worker down, so that an agent that breaks out of Wasm gets no more than the worker
//! holds: its pipes to the node and its own memory.
//!
//! On Linux, Landlock denies every file access, and tracing any process outside the sandbox.
//! Seccomp denies creating sockets and `io_uring` rings, whose operations would get past seccomp,
//! and acting on another process: signalling it, or changing its limits or scheduling. The worker
//! also asks the kernel for L1-D7's flushes between trust domains, where the CPU needs them. On
//! macOS, the worker starts itself again under `sandbox-exec`, with a profile that denies all but
//! starting the worker. A worker that can't lock down doesn't run.

use crate::Result;

/// Locks this process down as a worker. Call it before reading any untrusted input.
#[cfg(target_os = "linux")]
pub fn lock_down() -> Result<()> {
    use std::collections::BTreeMap;
    use std::{env, io};

    use landlock::{
        ABI, Access, AccessFs, CompatLevel, Compatible, Ruleset, RulesetAttr, RulesetCreated,
    };
    use rustix::process::{
        self, SpeculationFeature as Feature, SpeculationFeatureControl as Control,
    };
    use seccompiler::{
        BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
        SeccompRule,
    };

    // Handling every right and granting none denies all access to files not already open. ABI 3
    // is the first to cover truncation.
    Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(AccessFs::from_all(ABI::V3))
        .and_then(Ruleset::create)
        .and_then(RulesetCreated::restrict_self)
        .map_err(io::Error::other)?;

    // L1-D7's flushes between trust domains: a branch predictor barrier whenever the kernel
    // switches to or from the worker, no speculative store bypass, and, where the host allows it,
    // an L1D flush when the worker leaves a core. The kernel refuses where the CPU isn't affected
    // or the host has decided for every process, and either is fine.
    let _ = process::control_speculative_feature(
        Feature::IndirectBranchSpeculation,
        Control::FORCE_DISABLE,
    );
    let _ = process::control_speculative_feature(
        Feature::SpeculativeStoreBypass,
        Control::FORCE_DISABLE,
    );
    let _ = process::control_speculative_feature(
        Feature::FlushL1DCacheOnContextSwitchOutOfTask,
        Control::ENABLE,
    );

    let mut denied: BTreeMap<_, _> = [
        libc::SYS_socket,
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
    // The C library reads the worker's own limits as those of process 0.
    let another = SeccompCondition::new(0, SeccompCmpArgLen::Dword, SeccompCmpOp::Ne, 0)
        .and_then(|another| SeccompRule::new(vec![another]))
        .map_err(io::Error::other)?;
    denied.insert(libc::SYS_prlimit64, vec![another]);
    let filter = SeccompFilter::new(
        denied,
        SeccompAction::Allow,
        SeccompAction::Errno(libc::EPERM.unsigned_abs()),
        env::consts::ARCH.try_into().map_err(io::Error::other)?,
    )
    .map_err(io::Error::other)?;
    let filter = BpfProgram::try_from(filter).map_err(io::Error::other)?;
    seccompiler::apply_filter(&filter).map_err(io::Error::other)?;
    Ok(())
}

/// Locks this process down as a worker. Call it before reading any untrusted input.
#[cfg(target_os = "macos")]
pub fn lock_down() -> Result<()> {
    use std::ffi::OsString;
    use std::os::unix::process::CommandExt;
    use std::process::Command;
    use std::{env, fs};

    /// Set in a worker that runs under the profile.
    const LOCKED: &str = "COLOSSAL_WORKER_LOCKED";
    /// Beyond what the loader needs, the worker may only read its own program and the system's
    /// settings.
    const PROFILE: &str = r#"
        (version 1)
        (deny default)
        (import "dyld-support.sb")
        (allow process-exec file-read* (literal (param "WORKER")))
        (allow sysctl-read)
    "#;

    if env::var_os(LOCKED).is_some() {
        return Ok(());
    }
    let worker = fs::canonicalize(env::current_exe()?)?;
    let mut parameter = OsString::from("WORKER=");
    parameter.push(&worker);
    let err = Command::new("/usr/bin/sandbox-exec")
        .arg("-p")
        .arg(PROFILE)
        .arg("-D")
        .arg(parameter)
        .arg(&worker)
        .args(env::args_os().skip(1))
        .env_clear()
        .env(LOCKED, "1")
        .exec();
    Err(err.into())
}

/// Locks this process down as a worker. Call it before reading any untrusted input.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn lock_down() -> Result<()> {
    Err(crate::Error::Unsupported("workers on this platform"))
}
