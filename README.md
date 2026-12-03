# Colossal

Colossal is a runtime that runs millions of untrusted, stateful AI agents on few machines, with
strict consistency and zero ambient trust.

Each agent is a WebAssembly module. It runs in short, deterministic steps inside a sandbox with a
five-function host interface.

- **State:** explicit, journaled and replicated with Raft.
- **Outside calls:** held until the step that made them commits, then executed by a per-tenant
  gateway that alone holds the credentials.

> **Status:** the design is complete and stress-tested. Layer 1 (execution) is in development.
> Nothing here is ready for use.

## Principles

1. **Physics over legacy.** Every mechanism is justified by its measured cost in hardware units.
2. **Consistency first, stated precisely.** Safety never depends on clocks.
3. **Zero trust by default.** Agents are mutually hostile.
4. **Determinism where it buys correctness.**
5. **One commit point per partition.**
6. **Constraints flow upward**, from lower layers to higher ones.

## Documentation

| Document | What it covers |
| --- | --- |
| [Architecture](docs/design/architecture.md) | The full design: seven layers, guarantees, risks |
| [Engineering standards](docs/engineering/standards.md) | How code in this repository must be written |
| [Workflow](docs/engineering/workflow.md) | How changes are planned, built, verified and merged |
| [Layer 1 plan](docs/plan/layer-1.md) | The current build plan |
| [Decision records](docs/adr/README.md) | Every decision that changes the design |

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
