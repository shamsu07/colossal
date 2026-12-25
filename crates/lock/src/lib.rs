//! Locking a process down, so that code that takes it over gets no more than the process holds:
//! for a worker, its pipes to the node and its own memory; for a gateway, also its one tenant's
//! credentials and the network.
//!
//! On Linux, Landlock denies every file access but, for a gateway, reading what name resolution
//! needs, and tracing any process outside the sandbox. Seccomp denies creating `io_uring` rings,
//! whose operations would get past seccomp, and acting on another process: signalling it, or
//! changing its limits or scheduling. It denies a worker every socket, and a gateway all but IP
//! ones, which keeps it from the host's Unix sockets. The process also asks the kernel to
//! flush what the CPU remembers when it switches between tenants, where the CPU needs that. On macOS, the process starts itself
//! again under `sandbox-exec`, with a profile that denies all but starting it, and for a gateway,
//! connecting out over IP and asking the system's resolver. A process that can't lock down doesn't
//! run.

use std::io;

/// What a locked-down process may still do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sandbox {
    /// Nothing beyond its pipes.
    Worker,
    /// Also connect out, and resolve names to do so.
    Gateway,
}

/// What name resolution reads on Linux. The C library's lookup modules that load from disk stay out
/// of reach, so it uses the files and DNS it has built in.
#[cfg(target_os = "linux")]
const RESOLVER: [&str; 5] = [
    "/etc/hosts",
    "/etc/resolv.conf",
    "/etc/nsswitch.conf",
    "/etc/host.conf",
    "/etc/gai.conf",
];

/// Locks this process down. Call it before reading any untrusted input.
#[cfg(target_os = "linux")]
pub fn lock_down(sandbox: Sandbox) -> io::Result<()> {
    restrict_files(sandbox)?;
    flush_between_trust_domains();
    filter_system_calls(sandbox)
}

#[cfg(target_os = "linux")]
fn restrict_files(sandbox: Sandbox) -> io::Result<()> {
    use std::path::Path;

    use landlock::{
        ABI, Access, AccessFs, CompatLevel, Compatible, Ruleset, RulesetAttr, RulesetCreated,
        RulesetCreatedAttr, path_beneath_rules,
    };

    // Handling every right denies all access to files not already open, but what is granted. ABI
    // 3 is the first to cover truncation.
    let readable = match sandbox {
        Sandbox::Worker => &[][..],
        Sandbox::Gateway => &RESOLVER[..],
    };
    let readable = readable.iter().filter(|path| Path::new(path).exists());
    Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(AccessFs::from_all(ABI::V3))
        .and_then(Ruleset::create)
        .and_then(|ruleset| ruleset.add_rules(path_beneath_rules(readable, AccessFs::ReadFile)))
        .and_then(RulesetCreated::restrict_self)
        .map_err(io::Error::other)?;
    Ok(())
}

/// Best effort, unlike the other steps.
#[cfg(target_os = "linux")]
fn flush_between_trust_domains() {
    use rustix::process::{
        self, SpeculationFeature as Feature, SpeculationFeatureControl as Control,
    };

    // Against reading another tenant's memory by timing: a branch predictor barrier whenever the kernel
    // switches to or from the process, no speculative store bypass, and, where the host allows
    // it, an L1D flush when the process leaves a core. The kernel refuses where the CPU isn't
    // affected or the host has decided for every process, and either is fine.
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
}

#[cfg(target_os = "linux")]
fn filter_system_calls(sandbox: Sandbox) -> io::Result<()> {
    use std::collections::BTreeMap;
    use std::{env, io};

    use seccompiler::{
        BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
        SeccompRule,
    };

    let mut denied: BTreeMap<_, _> = [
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
    let another = SeccompCondition::new(0, SeccompCmpArgLen::Dword, SeccompCmpOp::Ne, 0)
        .and_then(|another| SeccompRule::new(vec![another]))
        .map_err(io::Error::other)?;
    denied.insert(libc::SYS_prlimit64, vec![another]);
    let sockets = match sandbox {
        Sandbox::Worker => Vec::new(),
        Sandbox::Gateway => {
            let not = |family: i32| {
                let family = family.unsigned_abs().into();
                SeccompCondition::new(0, SeccompCmpArgLen::Dword, SeccompCmpOp::Ne, family)
                    .map_err(io::Error::other)
            };
            let other = SeccompRule::new(vec![not(libc::AF_INET)?, not(libc::AF_INET6)?])
                .map_err(io::Error::other)?;
            vec![other]
        }
    };
    denied.insert(libc::SYS_socket, sockets);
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

/// Locks this process down. Call it before reading any untrusted input.
#[cfg(target_os = "macos")]
pub fn lock_down(sandbox: Sandbox) -> io::Result<()> {
    use std::ffi::OsString;
    use std::os::unix::process::CommandExt;
    use std::process::Command;
    use std::{env, fs};

    /// Set in a process that runs under the profile.
    const LOCKED: &str = "COLOSSAL_LOCKED";
    /// Beyond what the loader needs, the process may only read its own program and the system's
    /// settings.
    const PROFILE: &str = r#"
        (version 1)
        (deny default)
        (import "dyld-support.sb")
        (allow process-exec file-read* (literal (param "PROGRAM")))
        (allow sysctl-read)
    "#;
    /// A gateway may also connect out over IP, and ask the system's resolver for addresses over
    /// its socket, which the C library finds through the `/var` link.
    const GATEWAY: &str = r#"
        (allow network-outbound
            (remote ip)
            (remote unix-socket (path-literal "/private/var/run/mDNSResponder")))
        (allow file-read-metadata (literal "/var"))
    "#;

    if env::var_os(LOCKED).is_some() {
        return Ok(());
    }
    let program = fs::canonicalize(env::current_exe()?)?;
    let mut parameter = OsString::from("PROGRAM=");
    parameter.push(&program);
    let profile = match sandbox {
        Sandbox::Worker => PROFILE.to_owned(),
        Sandbox::Gateway => format!("{PROFILE}{GATEWAY}"),
    };
    let err = Command::new("/usr/bin/sandbox-exec")
        .arg("-p")
        .arg(profile)
        .arg("-D")
        .arg(parameter)
        .arg(&program)
        .args(env::args_os().skip(1))
        .env_clear()
        .env(LOCKED, "1")
        .exec();
    Err(err)
}

/// Locks this process down. Call it before reading any untrusted input.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn lock_down(_: Sandbox) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "sandboxes on this platform are not supported yet",
    ))
}
