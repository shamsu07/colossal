//! `colossal node DIR ID DEPTH NODES AGENT...` serves as node `ID` of a cluster, with its journals
//! in `DIR`. `NODES` lists every node as `ID=HOST:PORT,...`, and each `AGENT` is `ID:TENANT:WASM`.
//! Every node must be given the same cluster and agents.
//!
//! `colossal gateway` runs a tenant's gateway, which a node starts itself.
//!
//! With no arguments, a demo: ten thousand counter agents, two increments each, with a crash while
//! they wait on calls.
//!
//! The agents run in `colossal-worker`, which `cargo build` puts beside this program.

use std::path::Path;
use std::str::FromStr;
use std::time::Instant;
use std::{env, fs, io, process};

use colossal::{
    AgentId, Cluster, Gateways, Node, Partition, Result, Runtime, Template, TenantId, Workers,
};

const COUNTER: &[u8] = include_bytes!(env!("COUNTER_WASM"));
const AGENTS: u64 = 10_000;
const USAGE: &str =
    "usage: colossal [node DIR ID DEPTH ID=HOST:PORT,... ID:TENANT:WASM... | gateway]";

fn main() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.as_slice() {
        [] => demo(),
        [command] if command == "gateway" => colossal::serve_gateway(),
        [command, dir, id, depth, nodes, agents @ ..] if command == "node" => {
            let id = parse(id);
            let cluster = Cluster {
                nodes: nodes.split(',').map(|node| pair(node, '=')).collect(),
                depth: parse(depth),
            };
            let worker = env::current_exe()?.with_file_name("colossal-worker");
            let mut node = Node::open(Path::new(dir), id, cluster)?;
            for agent in agents {
                let (agent, rest): (u64, String) = pair(agent, ':');
                let (tenant, wasm): (u64, String) = pair(&rest, ':');
                let template = Template::new(&fs::read(wasm)?);
                node.add(AgentId(agent), TenantId(tenant), &template)?;
            }
            node.serve(&worker, Gateways::new(&env::current_exe()?))
        }
        _ => usage(),
    }
}

fn demo() -> Result<()> {
    let dir = env::temp_dir().join("colossal-demo");
    if let Err(err) = fs::remove_dir_all(&dir)
        && err.kind() != io::ErrorKind::NotFound
    {
        return Err(err.into());
    }
    fs::create_dir(&dir)?;
    let worker = env::current_exe()?.with_file_name("colossal-worker");
    let template = Template::new(COUNTER);
    let open = || -> Result<Runtime> {
        let mut runtime = Runtime::open(&dir.join("journal"), Partition::ALL, 1, &[1])?;
        runtime.campaign()?;
        for id in 0..AGENTS {
            runtime.add(AgentId(id), TenantId(1), &template)?;
        }
        Ok(runtime)
    };
    let started = Instant::now();

    let mut workers = Workers::new(&worker);
    let mut runtime = open()?;
    for id in (0..AGENTS).map(AgentId) {
        runtime.send(id, b"increment")?;
        runtime.send(id, b"increment")?;
    }
    let calls = runtime.run(&mut workers)?;
    println!("sent:     two increments to each of {AGENTS} agents");
    println!(
        "run:      {} agents read their count and wait on a call; the second increments queue",
        calls.len()
    );

    drop(runtime);
    let mut runtime = open()?;
    let mut calls = runtime.run(&mut workers)?;
    println!(
        "crash:    restarted from the journal, which released {} calls again",
        calls.len()
    );

    while !calls.is_empty() {
        let answered = calls.len();
        for call in calls {
            runtime.resume(&call, &external_call(&call.request))?;
        }
        calls = runtime.run(&mut workers)?;
        println!(
            "answer:   {answered} calls answered, {} new calls made",
            calls.len()
        );
    }

    let mut counted_two = 0;
    for id in (0..AGENTS).map(AgentId) {
        if runtime
            .state(id)?
            .get("count")
            .is_some_and(|count| count == "2")
        {
            counted_two += 1;
        }
    }
    println!(
        "done:     {counted_two} of {AGENTS} agents counted to 2 in {:.2?}",
        started.elapsed()
    );
    Ok(())
}

/// Stands in for the outside world.
fn external_call(request: &[u8]) -> Vec<u8> {
    match request {
        b"amount" => b"1".to_vec(),
        other => panic!("unexpected request: {:?}", String::from_utf8_lossy(other)),
    }
}

fn usage() -> ! {
    eprintln!("{USAGE}");
    process::exit(2)
}

fn parse<T: FromStr>(text: &str) -> T {
    text.parse().unwrap_or_else(|_| usage())
}

fn pair<A: FromStr, B: FromStr>(text: &str, separator: char) -> (A, B) {
    let (a, b) = text.split_once(separator).unwrap_or_else(|| usage());
    (parse(a), parse(b))
}
