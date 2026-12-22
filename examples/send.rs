//! Sends one event to an agent of a running cluster, then prints the agent's state.
//!
//! ```text
//! cargo run --example send -- [--tls CLIENT_DIR] DEPTH ID=HOST:PORT,... AGENT EVENT
//! ```
//!
//! `DEPTH`, the nodes and the agent are as `colossal node` was given them. Nodes started with
//! `--tls` need it here too, with a client's directory (see `docs/transport.md`).

use std::error::Error;
use std::path::Path;
use std::time::{Duration, Instant};
use std::{env, thread};

use colossal::{AgentId, Client, Cluster};

const USAGE: &str = "usage: send [--tls CLIENT_DIR] DEPTH ID=HOST:PORT,... AGENT EVENT";

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    let (tls, args) = match args.as_slice() {
        [flag, dir, rest @ ..] if flag == "--tls" => (Some(Path::new(dir)), rest),
        rest => (None, rest),
    };
    let [depth, nodes, agent, event] = args else {
        return Err(USAGE.into());
    };
    let nodes = nodes
        .split(',')
        .map(|node| {
            let (id, address) = node.split_once('=').ok_or(USAGE)?;
            Ok((id.parse()?, address.parse()?))
        })
        .collect::<Result<_, Box<dyn Error>>>()?;
    let cluster = Cluster {
        nodes,
        depth: depth.parse()?,
    };
    let mut client = match tls {
        Some(dir) => Client::with_tls(cluster, dir)?,
        None => Client::new(cluster),
    };
    let agent = AgentId(agent.parse()?);

    let before = client.state(agent)?;
    client.send(agent, event.as_bytes())?;
    // `send` returns once the event has committed, which can be before the agent has run it.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut state = client.state(agent)?;
    while state == before && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
        state = client.state(agent)?;
    }
    println!("{state:?}");
    Ok(())
}
