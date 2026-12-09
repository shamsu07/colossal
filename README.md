# Colossal

Colossal is a runtime for running very many untrusted, stateful AI agents on few machines, with
strict consistency and zero ambient trust.

Each agent is a WebAssembly module that runs in short, deterministic steps. An agent's durable
state is explicit key-value data. Its code runs in a locked-down worker process, one per tenant,
that can reach neither the journal nor the network. Workers keep no instances: each step starts a
fresh one and replays the journaled steps before it. Agents are spread over partitions, each
replicated by a Raft group of its own, and a message between partitions becomes exactly one event.
A node process holds a replica of every partition and talks to the other nodes over TCP.

> **Status:** early prototype. The full design is in
> [docs/design/architecture.md](docs/design/architecture.md). The code is built toward it in small,
> working steps.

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
2. The process crashes while they all wait. Only the journal file is left.
3. A restart reads the journal and releases the pending calls again.
4. Each answer goes to the agent's worker, which rebuilds the instance by replay. That finishes
   the first increment and starts the second.
5. Every agent ends with a count of 2.

## Contributing

[CONTRIBUTING.md](CONTRIBUTING.md) explains how we write the code and the checks to run before
pushing.

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
