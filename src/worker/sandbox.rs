//! Locking a worker down, so that an agent that breaks out of Wasm gets no more than the worker
//! holds: its pipes to the node and its own memory.
//!
//! On Linux, Landlock denies every file access and seccomp denies creating sockets and `io_uring`
//! rings, whose operations would get past seccomp. On macOS, the worker starts itself again under
//! `sandbox-exec`, with a profile that denies all but starting the worker. A worker that can't lock
//! down doesn't run.

use crate::Result;

/// Locks this process down as a worker. Call it before reading any untrusted input.
#[cfg(target_os = "linux")]
pub fn lock_down() -> Result<()> {
    use std::collections::BTreeMap;
    use std::{env, io};

    use landlock::{
        ABI, Access, AccessFs, CompatLevel, Compatible, Ruleset, RulesetAttr, RulesetCreated,
    };
    use seccompiler::{BpfProgram, SeccompAction, SeccompFilter};

    // Handling every right and granting none denies all access to files not already open. ABI 3
    // is the first to cover truncation.
    Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(AccessFs::from_all(ABI::V3))
        .and_then(Ruleset::create)
        .and_then(RulesetCreated::restrict_self)
        .map_err(io::Error::other)?;

    let denied = [libc::SYS_socket, libc::SYS_io_uring_setup].map(|call| (call, Vec::new()));
    let filter = SeccompFilter::new(
        BTreeMap::from(denied),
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
