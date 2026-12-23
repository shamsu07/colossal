//! Drives a cluster of simulated agents (`agents/workload`) and fakes the model and tools they
//! call, to see how unlike kinds of agents get along on the same nodes.
//!
//! ```text
//! workload agents MIX WASM         the agents to give `colossal node`
//! workload endpoints ADDRESS       its `--idempotent-endpoints` file, for services at ADDRESS
//! workload serve ADDRESS SPEED [FAULT=N,...]
//!                                  the fake services. Run one on each node's loopback.
//! workload drive MIX SECONDS SPEED DEPTH ID=HOST:PORT,... [TLS_DIR,...]
//! ```
//!
//! `MIX` is `all`, or a list such as `chat=2000:40000,crunch=30:1500`: how many agents of a kind,
//! and how many milliseconds each one's user waits after an answer before asking again. `SPEED`
//! divides those pauses and how long services take, 1 being lifelike. Each kind has a tenant of its
//! own, in the order of `KINDS`, so give one client directory for each of them. `N` calls in a
//! thousand meet a `FAULT` (see `services.rs`).
//!
//! Every event ends in one of five ways, which `drive` counts for each kind:
//!
//! - done: the agent answered
//! - done with a failed call: it answered after the kernel told it that a call had failed
//! - failed or refused: the agent's state says so under `rt.failed`. Its user asks again.
//! - stuck: none of these in half an hour, divided by `SPEED`, or in a minute if that is longer. No
//!   event should take that long, so the kernel lost it. The run names the agent.

mod services;
mod users;

use std::collections::BTreeMap;
use std::env;
use std::error::Error;
use std::net::SocketAddr;
use std::ops::Range;
use std::time::Duration;

use colossal::Cluster;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const USAGE: &str = "usage: workload agents MIX WASM | endpoints ADDRESS | \
                     serve ADDRESS SPEED [FAULT=N,...] | \
                     drive MIX SECONDS SPEED DEPTH ID=HOST:PORT,... [TLS_DIR,...]";

/// `chat` makes one model call with its history. `tools` makes 24 calls in turn, to the model and
/// to tools. `stream` makes one model call, and its user reads the answer as it arrives. `document`
/// reads megabytes. `crunch` only computes. `team` passes a message to the next agent. `rogue`
/// breaks its limits the first time that it gets an event, and handles it when its user asks again.
const KINDS: [&str; 7] = [
    "chat", "tools", "stream", "document", "crunch", "team", "rogue",
];
const ALL: &str = "chat=400:40000,tools=60:60000,stream=60:15000,document=20:60000,crunch=30:15000,\
                   team=300:1000";

#[derive(Clone)]
struct Kind {
    name: &'static str,
    tenant: usize,
    agents: Range<u64>,
    /// How long a user waits after an answer before asking again.
    pause: Duration,
}

fn main() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["agents", mix, wasm] => {
            for kind in parse_mix(mix)? {
                for id in kind.agents {
                    println!("{id}:{}:{wasm}", kind.tenant);
                }
            }
            Ok(())
        }
        ["endpoints", address] => {
            for tenant in 1..=KINDS.len() {
                for service in services::NAMES {
                    let streams = if service == "stream" { "\tstream" } else { "" };
                    println!("{tenant}\t{service}\thttp://{address}/{service}\tfake{streams}");
                }
            }
            Ok(())
        }
        ["serve", address, speed] => services::serve(address, speed.parse()?, ""),
        ["serve", address, speed, faults] => services::serve(address, speed.parse()?, faults),
        ["drive", mix, seconds, speed, depth, nodes, tls @ ..] if tls.len() < 2 => {
            let cluster = Cluster {
                nodes: parse_nodes(nodes)?,
                depth: depth.parse()?,
            };
            let seconds = Duration::from_secs(seconds.parse()?);
            let dirs: Option<Vec<_>> = tls.first().map(|dirs| dirs.split(',').collect());
            users::drive(
                &parse_mix(mix)?,
                seconds,
                speed.parse()?,
                &cluster,
                dirs.as_deref(),
            )
        }
        _ => Err(USAGE.into()),
    }
}

fn parse_mix(mix: &str) -> Result<Vec<Kind>> {
    let mix = if mix == "all" { ALL } else { mix };
    let mut next = 1;
    mix.split(',')
        .map(|part| {
            let (name, numbers) = part.split_once('=').ok_or(USAGE)?;
            let (count, pause) = numbers.split_once(':').ok_or(USAGE)?;
            let at = KINDS.iter().position(|kind| *kind == name).ok_or(USAGE)?;
            let agents = next..next + count.parse::<u64>()?;
            next = agents.end;
            Ok(Kind {
                name: KINDS[at],
                tenant: at + 1,
                agents,
                pause: Duration::from_millis(pause.parse()?),
            })
        })
        .collect()
}

fn parse_nodes(nodes: &str) -> Result<BTreeMap<u64, SocketAddr>> {
    nodes
        .split(',')
        .map(|node| {
            let (id, address) = node.split_once('=').ok_or(USAGE)?;
            Ok((id.parse()?, address.parse()?))
        })
        .collect()
}
