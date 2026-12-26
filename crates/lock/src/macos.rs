//! The lock on macOS: `sandbox-exec` and a profile.

use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::process::Command;
use std::{env, fs, io};

use crate::Sandbox;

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
/// A gateway may also connect out over IP, and ask the system's resolver for addresses over its
/// socket, which the C library finds through the `/var` link.
const GATEWAY: &str = r#"
    (allow network-outbound
        (remote ip)
        (remote unix-socket (path-literal "/private/var/run/mDNSResponder")))
    (allow file-read-metadata (literal "/var"))
"#;

/// A door gets its socket from the node, already bound.
const DOOR: &str = "
    (allow network-inbound (local tcp))
    (deny network-bind)
";

pub(crate) fn lock_down(sandbox: Sandbox) -> io::Result<()> {
    if env::var_os(LOCKED).is_some() {
        return Ok(());
    }
    let program = fs::canonicalize(env::current_exe()?)?;
    let mut parameter = OsString::from("PROGRAM=");
    parameter.push(&program);
    let profile = match sandbox {
        Sandbox::Worker | Sandbox::Engine { .. } => PROFILE.to_owned(),
        Sandbox::Gateway => format!("{PROFILE}{GATEWAY}"),
        Sandbox::Door => format!("{PROFILE}{DOOR}"),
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
