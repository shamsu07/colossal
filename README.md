# Colossal

Colossal is a runtime for running very many untrusted, stateful AI agents on few machines, with
strict consistency and zero ambient trust.

Each agent is a WebAssembly module that runs in short, deterministic steps. An agent's durable
state is explicit key-value data. An agent's in-memory instance is only a cache: it can be evicted
at any time and rebuilt by replaying its journaled steps.

> **Status:** early prototype. The full design is in
> [docs/design/architecture.md](docs/design/architecture.md). The code is built toward it in small,
> working steps.

## Try it

```sh
cargo run -p colossal
```

This runs the `greeter` agent through one invocation:

1. The agent reads its state.
2. It requests a simulated external call.
3. It is evicted while it waits.
4. It is rebuilt by replay when the result arrives.
5. It finishes and commits its new state.

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
