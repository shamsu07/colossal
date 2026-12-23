//! `colossal node DIR ID DEPTH NODES AGENT...` serves as node `ID` of a cluster, with its journal
//! and stores in `DIR`. `NODES` lists every node as `ID=HOST:PORT,...`, and each `AGENT` is
//! `ID:TENANT:WASM`. Every node must be given the same cluster and agents. Place
//! `--tls DIR` before any `--idempotent-endpoints FILE`, that before any `--once-endpoints FILE`,
//! that before any `--keep-history GIB`, and all of them before the agents. `--once-endpoints` names
//! the providers that would act again on a repeated call. `--keep-history` bounds the history on
//! disk by deleting the oldest. Leave it off on one node, since replay needs all of it.
//!
//! `colossal calls DEPTH NODES` lists, shows and settles calls to those providers (see `calls.rs`).
//!
//! `colossal replay JOURNAL DEPTH AGENT...` runs each step of the `AGENT`s, given as for `node`,
//! again from the history of their partitions, of depth `DEPTH`, in the journal at `JOURNAL`, and
//! prints those that ran to another outcome and the calls that operators settled. A node's journal
//! is `DIR/journal`. Run it on a stopped node's journal, or a copy. Gaps, unverified tails, no steps
//! or divergence exit 1.
//!
//! `colossal gateway` runs a tenant's gateway, which a node starts itself.
//!
//! `colossal backup DIR COPY` copies a stopped node's journal, archive and stores to a new
//! directory, `COPY`, and names the partitions whose oldest history is gone.
//! `colossal restore COPY DIR` checks such a copy and makes the node's new directory, `DIR`, from
//! it.
//!
//! `colossal demo` runs ten thousand counter agents, two increments each, with a crash while they
//! wait on calls, in a temporary directory that it removes.
//!
//! The agents run in `colossal-worker`, which `cargo build` puts beside this program.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::{self, ExitCode};
use std::str::FromStr;
use std::time::{Instant, UNIX_EPOCH};
use std::{env, fs, io};

use colossal::{
    AgentId, Cluster, Gateways, Node, Partition, Result, Runtime, Template, TenantId, Workers,
};

mod calls;

const COUNTER: &[u8] = include_bytes!(env!("COUNTER_WASM"));
const AGENTS: u64 = 10_000;
const USAGE: &str = "\
usage: colossal demo
       colossal --version
       colossal node DIR ID DEPTH ID=HOST:PORT,... [--tls DIR] [--idempotent-endpoints FILE] [--once-endpoints FILE] [--keep-history GIB] ID:TENANT:WASM...
       colossal calls DEPTH ID=HOST:PORT,... [--tls DIR] list
       colossal calls DEPTH ID=HOST:PORT,... [--tls DIR] show AGENT
       colossal calls DEPTH ID=HOST:PORT,... [--tls DIR] settle AGENT CALL --happened REPLY_FILE
       colossal calls DEPTH ID=HOST:PORT,... [--tls DIR] settle AGENT CALL --did-not-happen REASON
       colossal replay JOURNAL DEPTH ID:TENANT:WASM...
       colossal backup DIR COPY
       colossal restore COPY DIR
       colossal gateway";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.as_slice() {
        [command] if command == "demo" => demo(),
        [command] if command == "gateway" => colossal::serve_gateway(),
        [flag] if flag == "--version" => {
            println!("colossal {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        [command, dir, id, depth, nodes, rest @ ..] if command == "node" => {
            serve(Path::new(dir), parse(id), parse_cluster(depth, nodes), rest)
        }
        [command, depth, nodes, rest @ ..] if command == "calls" => {
            calls::run(parse_cluster(depth, nodes), rest)
        }
        [command, from, to] if command == "backup" => {
            let starts = colossal::backup(Path::new(from), Path::new(to))?;
            for (partition, first) in starts.iter().enumerate().filter(|&(_, &first)| first > 1) {
                println!(
                    "partition {partition}: history kept from entry {first} on, too late for replay"
                );
            }
            Ok(())
        }
        [command, from, to] if command == "restore" => {
            colossal::restore(Path::new(from), Path::new(to))
        }
        [command, journal, depth, agents @ ..] if command == "replay" => {
            replay(journal, parse(depth), agents)
        }
        _ => usage(),
    }
}

fn serve(dir: &Path, id: u64, cluster: Cluster, mut args: &[String]) -> Result<()> {
    let tls = take_option(&mut args, "--tls");
    let mut gateways = Gateways::new(&env::current_exe()?);
    if let Some(file) = take_option(&mut args, "--idempotent-endpoints") {
        gateways.add_endpoints(&fs::read_to_string(file)?)?;
    }
    if let Some(file) = take_option(&mut args, "--once-endpoints") {
        gateways.add_once_endpoints(&fs::read_to_string(file)?)?;
    }
    let history: Option<u64> = take_option(&mut args, "--keep-history").map(parse);
    let mut node = Node::open(dir, id, cluster)?;
    if let Some(gib) = history {
        node.keep_history(gib.saturating_mul(1 << 30));
    }
    let mut templates = HashMap::new();
    for agent in args {
        let (agent, tenant, template) = parse_agent(agent, &mut templates)?;
        node.add(agent, tenant, &template)?;
    }
    match tls {
        Some(dir) => node.serve_tls(&worker()?, gateways, Path::new(dir)),
        None => node.serve(&worker()?, gateways),
    }
}

fn replay(journal: &str, depth: u8, agents: &[String]) -> Result<()> {
    if agents.is_empty() {
        usage();
    }
    let mut templates = HashMap::new();
    let mut partitions: BTreeMap<Partition, Vec<_>> = BTreeMap::new();
    for agent in agents {
        let agent = parse_agent(agent, &mut templates)?;
        let partition = Partition::of(agent.0, depth);
        partitions.entry(partition).or_default().push(agent);
    }
    let mut workers = Workers::new(&worker()?);
    let mut diverged = false;
    for (partition, agents) in partitions {
        let replay = colossal::replay(Path::new(journal), partition, &agents, &mut workers)?;
        for divergence in &replay.diverged {
            println!("{divergence}");
        }
        for settlement in &replay.settled {
            println!("{}", calls::describe(settlement));
        }
        println!(
            "{partition:?}: ran {} steps again from {} entries: {} diverged",
            replay.steps,
            replay.entries,
            replay.diverged.len()
        );
        match replay.gap {
            Some(1) => println!(
                "the history lacks entry 1, as it does once the node has deleted its oldest \
                 history, or if it began from a leader's snapshot; nothing ran, since replay needs \
                 every entry: use the journal of a node without --keep-history"
            ),
            Some(gap) => println!(
                "the history lacks entry {gap}, as it does where the node took a leader's \
                 snapshot; replay another node's journal for what follows"
            ),
            None => {}
        }
        if replay.last > replay.committed {
            println!(
                "commit confirmed through {}, tail through {} unverified",
                replay.committed, replay.last
            );
        }
        diverged |= !replay.diverged.is_empty()
            || replay.gap.is_some()
            || replay.last > replay.committed
            || replay.steps == 0;
    }
    if diverged {
        process::exit(1);
    }
    Ok(())
}

/// An agent as `ID:TENANT:WASM`. Agents given the same file share its template, held in
/// `templates` by path, so a worker compiles it once for all of them.
fn parse_agent(
    text: &str,
    templates: &mut HashMap<String, Template>,
) -> Result<(AgentId, TenantId, Template)> {
    let (agent, rest): (u64, String) = pair(text, ':');
    let (tenant, wasm): (u64, String) = pair(&rest, ':');
    let template = match templates.entry(wasm) {
        Entry::Occupied(entry) => entry.get().clone(),
        Entry::Vacant(entry) => {
            let template = Template::new(&fs::read(entry.key())?);
            entry.insert(template).clone()
        }
    };
    Ok((AgentId(agent), TenantId(tenant), template))
}

fn worker() -> Result<PathBuf> {
    Ok(env::current_exe()?.with_file_name("colossal-worker"))
}

fn demo() -> Result<()> {
    // A new name each time, so that removing it afterwards removes only what this run wrote.
    let now = UNIX_EPOCH.elapsed().map_err(io::Error::other)?;
    let name = format!("colossal-demo-{}-{}", process::id(), now.as_nanos());
    let dir = env::temp_dir().join(name);
    fs::create_dir(&dir)?;
    let ran = run_demo(&dir);
    fs::remove_dir_all(&dir)?;
    ran
}

fn run_demo(dir: &Path) -> Result<()> {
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

    let mut workers = Workers::new(&worker()?);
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

/// The value of the option `name`, if it comes next in `args`.
fn take_option<'a>(args: &mut &'a [String], name: &str) -> Option<&'a str> {
    let [flag, value, rest @ ..] = *args else {
        return None;
    };
    (flag == name).then(|| {
        *args = rest;
        value.as_str()
    })
}

fn parse_cluster(depth: &str, nodes: &str) -> Cluster {
    Cluster {
        nodes: nodes.split(',').map(|node| pair(node, '=')).collect(),
        depth: parse(depth),
    }
}

fn parse<T: FromStr>(text: &str) -> T {
    text.parse().unwrap_or_else(|_| usage())
}

fn pair<A: FromStr, B: FromStr>(text: &str, separator: char) -> (A, B) {
    let (a, b) = text.split_once(separator).unwrap_or_else(|| usage());
    (parse(a), parse(b))
}
