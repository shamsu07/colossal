<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/logo/colossal-dark.svg">
    <img src="docs/assets/logo/colossal.svg" width="440" alt="Colossal">
  </picture>
</h1>

<p align="center">
  <strong>Run more agents on fewer machines.</strong><br>
  A Rust runtime for stateful AI agents with sandboxed workers per tenant and crash recovery.
</p>

<p align="center">
  <a href="https://github.com/shamsu07/colossal/actions/workflows/ci.yml"><img alt="CI on main" src="https://github.com/shamsu07/colossal/actions/workflows/ci.yml/badge.svg?branch=main"></a>
  <a href="docs/roadmap.md"><img alt="Status: experimental" src="https://img.shields.io/badge/status-experimental-985212?labelColor=253B33"></a>
  <a href="rust-toolchain.toml"><img alt="Rust 1.98.1" src="https://img.shields.io/badge/Rust-1.98.1-005231?logo=rust&amp;logoColor=white&amp;labelColor=253B33"></a>
  <a href="agents/counter/src/lib.rs"><img alt="Agents run on WebAssembly" src="https://img.shields.io/badge/agents-WebAssembly-005231?logo=webassembly&amp;logoColor=white&amp;labelColor=253B33"></a>
  <a href="LICENSE"><img alt="FSL-1.1-ALv2 license" src="https://img.shields.io/badge/license-FSL--1.1--ALv2-005231?labelColor=253B33"></a>
</p>

<p align="center">
  <a href="#quickstart">Quickstart</a> &nbsp;·&nbsp;
  <a href="#run-a-cluster">Run a cluster</a> &nbsp;·&nbsp;
  <a href="#how-it-works">How it works</a> &nbsp;·&nbsp;
  <a href="#documentation">Documentation</a> &nbsp;·&nbsp;
  <a href="#contributing">Contributing</a>
</p>

Colossal runs agents in short WebAssembly steps and records each step in a journal
replicated with Raft. While one agent waits for a tool, its worker can discard the
instance and run another agent. When the answer arrives, a fresh instance replays
the earlier steps and continues from the recorded result, even after a restart.

> [!IMPORTANT]
> **Colossal is experimental.** The [changelog](CHANGELOG.md) says what each release does and what
> is missing. We reserve `1.0.0` for the first production-ready one, and the
> [roadmap](docs/roadmap.md#ready-for-production) lists what it still needs.

## Quickstart

Run **10,000 agents through a restart** on one machine. The demo simulates the external
service locally, so you need no API key or cluster.

On [Linux 6.8 or later](docs/linux-checks.md#supported-kernels) on x86-64, download it:

```sh
curl -LO https://github.com/shamsu07/colossal/releases/download/v0.1.0/colossal-0.1.0-x86_64-linux.tar.gz
tar -xzf colossal-0.1.0-x86_64-linux.tar.gz
./colossal-0.1.0-x86_64-linux/colossal demo
```

Or build it, on Linux or macOS. Install [rustup](https://rustup.rs/), a C/C++ build toolchain, and the Protocol Buffers
compiler (`protoc`). The [toolchain file](rust-toolchain.toml) pins Rust and the Wasm target.

- **macOS** — Install the Xcode Command Line Tools and run `brew install protobuf`.
  The development sandbox uses `sandbox-exec`.
- **Debian or Ubuntu** — Run `sudo apt install build-essential protobuf-compiler openssl`.
  Workers require [Linux 6.8 or later](docs/linux-checks.md#supported-kernels) with Landlock and
  seccomp enabled.

```sh
git clone https://github.com/shamsu07/colossal.git
cd colossal
cargo build --release --locked --bins
./target/release/colossal demo
```

The build produces both `colossal` and `colossal-worker`. Keep them together. The demo runs in a
temporary directory and removes it.

Each counter gets two increments. It reads its count, asks the service how much to add,
and waits. The demo drops the runtime while all 10,000 agents are waiting, then reopens
the journal. The second increment can run only after the first one finishes.

```text
sent:     two increments to each of 10000 agents
run:      10000 agents read their count and wait on a call; the second increments queue
crash:    restarted from the journal, which released 10000 calls again
answer:   10000 calls answered, 10000 new calls made
answer:   10000 calls answered, 0 new calls made
done:     10000 of 10000 agents counted to 2 in 1.26s
```

The elapsed time above is from one run. The check is that **every counter reaches 2**.
See the [demo driver](src/bin/colossal/main.rs) and the counter in [Rust](agents/counter/src/lib.rs)
or [Go](agents/counter-go/main.go).

## Run a cluster

Three nodes on one machine, an agent, and a stand-in for the service that the agent calls:

```sh
cargo build --release --locked --bins --examples
cargo build --release --locked --target wasm32-unknown-unknown \
  --manifest-path agents/counter/Cargo.toml --target-dir target/agents

mkdir -p target/cluster
printf '1\tamount\thttp://127.0.0.1:8080/\tunused\n' > target/cluster/endpoints
NODES=1=127.0.0.1:7001,2=127.0.0.1:7002,3=127.0.0.1:7003
AGENT=1:1:target/agents/wasm32-unknown-unknown/release/counter.wasm

./target/release/examples/provider 127.0.0.1:8080 &
for id in 1 2 3; do
  ./target/release/colossal node "target/cluster/$id" "$id" 0 "$NODES" \
    --idempotent-endpoints target/cluster/endpoints "$AGENT" &
done
./target/release/examples/send 0 "$NODES" 1 increment
```

`AGENT` is agent 1 of tenant 1, and the endpoints file gives tenant 1 a tool named `amount`: its URL
and the bearer token to send. The `0` makes one partition (`3` would make eight). `send` prints
`{"count": "1"}`. Stop a node and send again, and the other two carry on from there:

```sh
pkill -f "colossal node target/cluster/1"
./target/release/examples/send 0 "$NODES" 1 increment
```

Start node 1 again with the same command and it catches up. To stop everything, run
`pkill -f target/cluster; pkill -f examples/provider`.

The other commands work on a stopped node: `backup`, `restore` and `replay`. Run `colossal`
with no arguments to see what each one takes.

## How it works

Each agent has an ID, an ordered inbox, and durable key-value state. It handles one event
at a time. An event can span several steps if the agent waits for external calls.
In a cluster, each partition has its own Raft group. Every node holds a replica of
every partition.

| When | What Colossal does |
| --- | --- |
| An event arrives | Routes it to the agent's partition. A successful send acknowledges the input, which can still be waiting to run. |
| A step runs | Starts a fresh Wasm instance in a tenant-specific worker. The worker has no direct access to the network, journal, or provider credentials. |
| An agent calls a tool | Commits the step before releasing the request to the tenant's HTTP gateway. The worker is free while the call is outstanding. |
| A leader fails | A new leader recovers committed work from the replicated journal and checkpoints. Followers apply recorded outcomes without running the agent code. |
| You investigate a run | Offline replay checks recorded steps for divergence and reports gaps or unconfirmed history. |

**External writes need provider support.** A provider can accept a request just before a
node fails to record the response. The gateway sends a stable `Idempotency-Key`, and a provider
that deduplicates it can be called again. Colossal sends a call to
[any other provider](docs/semantics.md#providers-that-would-act-twice) at most once, and holds it for
an operator if the answer is lost.

For a closer look, start with the [Rust API](src/lib.rs). Embed a `Runtime` to control a
single partition, or run a `Node` and use a `Client` over TCP. External connections require
[mutual TLS](docs/transport.md). Plaintext loopback trusts every local process.

## Documentation

| Goal | Guide |
| --- | --- |
| See what's implemented and what's still open | [Roadmap](docs/roadmap.md) · [Design of 0.2.0](docs/design/kernel.md) · [Boundaries](docs/design/boundaries.md) |
| Configure a cluster | [Peer identity and tenant access](docs/transport.md) · [Resource limits](docs/limits.md) |
| Recover or upgrade a deployment | [Backup, restore, and migration](docs/storage.md) · [Offline replay](docs/semantics.md#offline-replay) |
| Evaluate performance and failure recovery | [Measurements](docs/measurements.md) · [Linux test procedure](docs/linux-checks.md) |

## Contributing

Read [CONTRIBUTING.md](CONTRIBUTING.md) for the module guide, coding conventions, and
test strategy. The authentication tests use the `openssl` command to create temporary
certificates.

```sh
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

For a recovery bug, [open an issue](https://github.com/shamsu07/colossal/issues) with the
commit, OS, steps to reproduce, and the failing simulation seed if available.

## License

Colossal is [fair source](https://fair.io/about/). Its code is under the
[Functional Source License 1.1](LICENSE), and each version moves to Apache 2.0 two years
after we publish it.

You can run Colossal for free, in production and at any size, on your own machines or
rented ones. You can change it, and you can build products on it and sell them. You can't
sell Colossal itself, hosted or not, or a product made from it that does much the same.
The license has the exact terms.

A product may let its customers add agents of their own if they buy it for something else,
such as customer support. If what they buy is a place to run agents,
[ask us](https://github.com/shamsu07/colossal/issues) first.

The [agents](agents), the [examples](examples), and the documentation are under the
[Apache License 2.0](licenses/Apache-2.0.txt), so you can copy them into your own code.
So is everything we published before the license changed, including 0.1.0. See
[NOTICE](NOTICE) for attribution.

The rhino logos are under neither license. You may copy, display, and distribute
them unchanged to identify Colossal, including in forks. Other uses require permission.
