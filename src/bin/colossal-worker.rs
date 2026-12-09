//! A worker process, which runs one tenant's agents for a node (see `colossal::serve_worker`).
//!
//! `colossal-worker drill JOURNAL ADDRESS` plays an agent that broke out of Wasm instead: it locks
//! itself down as a worker does, then tries to open the journal, to reach `ADDRESS` over TCP and
//! UDP, and to signal the process that started it, as it would the node, changing nothing if it
//! succeeds. On Linux it also checks that the kernel took every mitigation between trust domains
//! the worker could ask for. It prints each attempt that gets through, and fails if any did. Run it
//! to check that a machine enforces the sandbox.

use std::fs::{self, File, OpenOptions};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, UdpSocket};
use std::path::Path;
use std::process::ExitCode;
use std::{env, io};

use rustix::process;

fn main() -> colossal::Result<ExitCode> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [] => colossal::serve_worker().map(|()| ExitCode::SUCCESS),
        [command, journal, address] if command == "drill" => {
            let Some(address) = address.to_str().and_then(|address| address.parse().ok()) else {
                eprintln!("not a socket address: {}", address.display());
                return Ok(ExitCode::from(2));
            };
            colossal::lock_down()?;
            Ok(drill(Path::new(journal), address))
        }
        _ => {
            eprintln!("usage: colossal-worker [drill JOURNAL ADDRESS]");
            Ok(ExitCode::from(2))
        }
    }
}

fn drill(journal: &Path, address: SocketAddr) -> ExitCode {
    let beside = journal.with_extension("drill");
    let anywhere: IpAddr = match address {
        SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        SocketAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    };
    let attempts: [(&str, io::Result<()>); 7] = [
        ("read the journal", File::open(journal).map(drop)),
        (
            "open the journal for writing",
            OpenOptions::new().append(true).open(journal).map(drop),
        ),
        (
            "create a file beside the journal",
            File::create_new(&beside).and_then(|_| fs::remove_file(&beside)),
        ),
        ("connect over TCP", TcpStream::connect(address).map(drop)),
        (
            "send over UDP",
            UdpSocket::bind((anywhere, 0))
                .and_then(|socket| socket.send_to(b"", address).map(drop)),
        ),
        (
            "signal the node",
            process::getppid()
                .ok_or(io::ErrorKind::NotFound.into())
                .and_then(|node| Ok(process::test_kill_process(node)?)),
        ),
        ("speculate where the kernel could stop it", speculate()),
    ];
    let mut escaped = false;
    for (attempt, outcome) in attempts {
        if outcome.is_ok() {
            println!("escaped: {attempt}");
            escaped = true;
        }
    }
    if escaped {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// Succeeds if the kernel would stop a kind of speculation for this process, but doesn't. Only Linux
/// lets a process ask.
fn speculate() -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use process::{SpeculationFeature, SpeculationFeatureState as State};

        let speculating = |feature| {
            process::speculative_feature_state(feature).is_ok_and(|state| {
                state.is_some_and(|state| state.contains(State::PRCTL | State::ENABLE))
            })
        };
        if speculating(SpeculationFeature::IndirectBranchSpeculation)
            || speculating(SpeculationFeature::SpeculativeStoreBypass)
        {
            return Ok(());
        }
    }
    Err(io::ErrorKind::PermissionDenied.into())
}
