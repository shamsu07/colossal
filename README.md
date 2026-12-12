# Colossal

Colossal is an experimental runtime for stateful AI agents. It replicates agent work with
Raft and can resume a waiting agent after a process crash.

Each agent is a WebAssembly module that runs in short, deterministic steps. An agent's durable
state is explicit key-value data. Its code runs in a tenant-specific worker process
that can reach neither the journal nor the network. Each step starts a fresh Wasm instance and
replays earlier steps in the invocation. Each partition has its own Raft group. A message
crosses partitions only after the sender commits it.
A node process holds a replica of every partition and talks to the other nodes over TCP.

> **Early prototype.** Run on a trusted private network. Peers and clients are unauthenticated.
> Existing per-partition journals require migration before upgrade. The new binary refuses
> that layout. See the [roadmap](docs/roadmap.md) for supported recovery and HTTP contracts,
> the [measurements](docs/measurements.md#shared-journal-and-verified-execution) for local
> load results and the [design](docs/design/architecture.md) for longer-term goals.

## Try it

Building needs `protoc`, the Protocol Buffers compiler, for the Raft library's messages:
`brew install protobuf` on macOS, or `apt install protobuf-compiler` on Debian and Ubuntu.

```sh
cargo build
cargo run
```

The build includes `colossal-worker`, the program agents run in. The demo runs ten thousand
`counter` agents. For each increment, a counter reads its count, asks a
simulated external service how much to add, and writes the sum. Each agent gets two increments:

1. Every agent starts its first increment and waits on its call. The second increment queues
   behind it, because an agent runs one invocation at a time.
2. The demo drops the runtime while the agents wait, keeping its journal and store.
3. A restart reads the journal and releases the pending calls again.
4. Each answer goes to the agent's worker, which rebuilds the instance by replay. That finishes
   the first increment and starts the second.
5. Every agent ends with a count of 2.

## Contributing

[CONTRIBUTING.md](CONTRIBUTING.md) explains how we write the code and the checks to run before
pushing.

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
