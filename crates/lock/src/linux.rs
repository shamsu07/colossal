//! The lock on Linux: Landlock, seccomp and resource limits.

use std::io;
use std::path::Path;

use landlock::{
    ABI, Access, AccessFs, CompatLevel, Compatible, Ruleset, RulesetAttr, RulesetCreated,
    RulesetCreatedAttr, path_beneath_rules,
};
use rustix::process::{
    self, DumpableBehavior, Resource, Rlimit, Signal, SpeculationFeature as Feature,
    SpeculationFeatureControl as Control,
};

use crate::Sandbox;

mod filter;

/// The addresses that WebAssembly reserves for a memory of 4 GiB, and room for guards and for what
/// the program has mapped before.
const RESERVED: u64 = 5 << 30;

/// What name resolution reads. The C library's lookup modules that load from disk stay out of
/// reach, so it uses the files and DNS it has built in.
const RESOLVER: [&str; 5] = [
    "/etc/hosts",
    "/etc/resolv.conf",
    "/etc/nsswitch.conf",
    "/etc/host.conf",
    "/etc/gai.conf",
];

pub(crate) fn lock_down(sandbox: Sandbox) -> io::Result<()> {
    if let Sandbox::Engine { memory } = sandbox {
        limit(memory)?;
    }
    restrict_files(sandbox)?;
    flush_between_trust_domains();
    filter::apply(sandbox)
}

fn limit(memory: u64) -> io::Result<()> {
    // Counts the private memory that a process may write to, touched or not, but for its stack,
    // which has a limit of its own. The filter allows no other kind. What is only reserved isn't
    // counted, so WebAssembly can have its address space.
    set_limit(Resource::Data, memory)?;
    // Counts all addresses. To read from 2 MiB of them makes the kernel keep a page, even where
    // there is no memory, so this is what bounds those pages.
    set_limit(Resource::As, memory.saturating_add(RESERVED))?;
    set_limit(Resource::Core, 0)?;
    // A system that hands core dumps to a program does so whatever the limit is.
    process::set_dumpable_behavior(DumpableBehavior::NotDumpable)?;
    // If the parent is gone already, the process finds its stdin closed.
    process::set_parent_process_death_signal(Some(Signal::KILL))?;
    Ok(())
}

fn set_limit(resource: Resource, most: u64) -> io::Result<()> {
    let limit = Rlimit {
        current: Some(most),
        maximum: Some(most),
    };
    Ok(process::setrlimit(resource, limit)?)
}

fn restrict_files(sandbox: Sandbox) -> io::Result<()> {
    // Handling every right denies all access to files not already open, but what is granted. ABI
    // 3 is the first to cover truncation.
    let readable = match sandbox {
        Sandbox::Worker | Sandbox::Engine { .. } | Sandbox::Door => &[][..],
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
fn flush_between_trust_domains() {
    // Against reading another tenant's memory by timing: a branch predictor barrier whenever the
    // kernel switches to or from the process, no speculative store bypass, and, where the host
    // allows it, an L1D flush when the process leaves a core. The kernel refuses where the CPU
    // isn't affected or the host has decided for every process, and either is fine.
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
