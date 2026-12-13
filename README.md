<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/colossal-dark.svg">
    <img src="colossal-logo.svg" width="156" height="156" alt="Colossal rhino">
  </picture>
</p>

<h1 align="center">Colossal</h1>

<p align="center">
  <strong>Run more agents on fewer machines.</strong><br>
  A Rust runtime for stateful AI agents with sandboxed workers per tenant and crash recovery.
</p>

<p align="center">
  <a href="https://github.com/shamsu07/colossal/actions/workflows/ci.yml"><img alt="CI on main" src="https://github.com/shamsu07/colossal/actions/workflows/ci.yml/badge.svg?branch=main"></a>
  <a href="docs/roadmap.md"><img alt="Status: experimental" src="https://img.shields.io/badge/status-experimental-985212?labelColor=253B33"></a>
  <a href="rust-toolchain.toml"><img alt="Rust 1.98.1" src="https://img.shields.io/badge/Rust-1.98.1-005231?logo=rust&amp;logoColor=white&amp;labelColor=253B33"></a>
  <a href="agents/counter/src/lib.rs"><img alt="Agents run on WebAssembly" src="https://img.shields.io/badge/agents-WebAssembly-005231?logo=webassembly&amp;logoColor=white&amp;labelColor=253B33"></a>
  <a href="LICENSE"><img alt="Apache-2.0 license" src="https://img.shields.io/badge/license-Apache--2.0-005231?labelColor=253B33"></a>
</p>

<p align="center">
  <a href="#quickstart">Quickstart</a> &nbsp;·&nbsp;
  <a href="#how-it-works">How it works</a> &nbsp;·&nbsp;
  <a href="#documentation">Documentation</a> &nbsp;·&nbsp;
  <a href="#contributing">Contributing</a>
</p>

Colossal runs agents in short WebAssembly steps and records each step in a journal
replicated with Raft. While one agent waits for a tool, its worker can discard the
instance and run another agent. When the answer arrives, a fresh instance replays
the earlier steps and continues from the recorded result, even after a restart.

> [!IMPORTANT]
> **Colossal is experimental.** The current development version is [`0.1.0`](Cargo.toml).
> We reserve `1.0.0` for the first production-ready release. The [roadmap](docs/roadmap.md)
> tracks the remaining performance, isolation, and recovery checks on independent Linux hosts.

## Quickstart

Run **10,000 agents through a restart** on one machine. The demo simulates the external
service locally, so you need no API key or cluster.

Install [rustup](https://rustup.rs/), a C/C++ build toolchain, and the Protocol Buffers
compiler (`protoc`). The [toolchain file](rust-toolchain.toml) pins Rust and the Wasm target.

- **macOS** — Install the Xcode Command Line Tools and run `brew install protobuf`.
  The development sandbox uses `sandbox-exec`.
- **Debian or Ubuntu** — Run `sudo apt install build-essential protobuf-compiler openssl`.
  Workers require a Linux kernel with Landlock ABI 3 or later and seccomp enabled.

```sh
git clone https://github.com/shamsu07/colossal.git
cd colossal
cargo build --release --locked --bins
TMPDIR="$PWD/target" ./target/release/colossal
```

The build produces both `colossal` and `colossal-worker`. Keep them together. Each run
recreates `target/colossal-demo`.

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
See the [demo driver](src/main.rs) and the counter in [Rust](agents/counter/src/lib.rs)
or [Go](agents/counter-go/main.go).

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
node fails to record the response. The gateway sends a stable `Idempotency-Key`. Configure
only providers that deduplicate that key and return the original result throughout the
recovery window. See [workers and calls](docs/roadmap.md#3-workers-and-calls).

For a closer look, start with the [Rust API](src/lib.rs). Embed a `Runtime` to control a
single partition, or run a `Node` and use a `Client` over TCP. External connections require
[mutual TLS](docs/transport.md). Plaintext loopback trusts every local process.

## Documentation

| Goal | Guide |
| --- | --- |
| See what's implemented and what's still open | [Roadmap](docs/roadmap.md) · [Architecture and design goals](docs/design/architecture.md) |
| Configure a cluster | [Peer identity and tenant access](docs/transport.md) · [Resource limits](docs/limits.md) |
| Recover or upgrade a deployment | [Backup, restore, and migration](docs/storage.md) · [Offline replay](docs/roadmap.md#6-offline-replay) |
| Evaluate performance and failure recovery | [Measurements](docs/measurements.md#kernel-validation) · [Linux test procedure](docs/linux-checks.md) |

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

Colossal's code, examples, and documentation are licensed under the
[Apache License, Version 2.0](LICENSE). See [NOTICE](NOTICE) for attribution.

The rhino logos are excluded from Apache 2.0. You may copy, display, and distribute
them unchanged to identify Colossal, including in forks. Other uses require permission.
