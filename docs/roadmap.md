# Roadmap

**Stage 10 is in progress. All five freeze gates are open.** The [architecture](design/architecture.md)
defines the targets. The [production checklist](#before-production) also covers the operator
work needed for 1.0.0. The [measurements](measurements.md) come from one machine. The [Linux host
trials](linux-checks.md) remain.

## Freeze criteria

| Gate | Checked locally | Required before freeze |
|---|---|---|
| Commit latency | With a RAM volume per node, one to 64 clients on one and eight partitions [commit](measurements.md#commit-latency) within 1.32 ms at p50 and 3.06 ms at p99. That is inside the cloud bound before any network delay, and outside the bare-metal one. | Say what rate counts as heavy load. Run the complete matrix on three machines with their own drives and meet G3.2. |
| Resource limits | [Budgets](limits.md) for work, histories, worker jobs, sockets, reads and snapshot transfers. | Measure total resident memory and queue growth at saturation. Recover representative large partitions while measuring metadata size and disk headroom. |
| Trust boundaries | [Mutual TLS](transport.md), pinned peer IDs, client tenant checks, scoped retries and macOS sandbox tests. | Pass the worker and gateway isolation drills on each target Linux kernel. |
| Failure recovery | Seeded faults, mixed-tenant load and abrupt full process restarts with checked counts. | Repeat sustained load and machine power loss with a surviving quorum, then force the recovered voter to participate. |
| Data compatibility | [Backup and restore](storage.md) of three stopped voters, plus a compacted single-voter legacy import. | Restore a stopped deployment on the target storage. Keep unsupported layouts and execution profiles out of the upgrade path. |

## Stages

| Stage | Contract | Evidence |
|---|---|---|
| 1. Replay after eviction | Start a fresh Wasm instance and reconstruct the open invocation from its recorded steps. | [Replay](../tests/runtime/replay.rs) |
| 2. Survive restarts | Recover queued events, pending calls, received results and committed state. Keep the journal and its matching stores together. | [Recovery](../tests/runtime/recovery.rs) |
| 3. Many agents | Each agent handles one invocation at a time. A wait releases the worker and keeps the mailbox ordered. | [Runtime](../tests/runtime/invocations.rs) |
| 4. Deterministic steps | Meter guest instructions and host copies. Record time, random seed, results and outcomes, including steps with no output. | [Worker](../src/worker.rs) |
| 5. Messaging | Require a capability. Deliver a committed message or one bounce. Preserve order and deduplicate retries. | [Partitions](../tests/runtime/partitions.rs) |
| 6. External calls | Give a configured HTTP provider a stable idempotency key. Persist a response before relying on the continuation. | [Gateway](../tests/runtime/gateway.rs) |
| 7. Cost | Measure startup, execution, replay and memory for Rust and Go guests. | [Measurements](measurements.md#cost-of-a-step) |
| 8. Replication | Recover committed work across leader replacement within a fixed Raft group. | [Replica](../src/replica.rs) and [simulation](../tests/runtime/simulation.rs) |
| 9. Isolation | Keep guest execution in tenant-specific workers. Keep credentials in the trusted node and tenant gateway. | [Isolation](../tests/runtime/isolation.rs) |
| 10. Scale and operations | Run a partitioned cluster over TCP, bound work, recover snapshots, verify histories and measure applied work. | Local checks pass. The [three-machine run](measurements.md#three-machine-procedure) is open. |

## Stage 10

The cluster works as [semantics](semantics.md) describes: partitions, retries, workers, external
calls, admission, recovery and offline replay. What remains is the evidence below.

### Load and failure testing

The [load harness](../tests/runtime/load.rs) times input acknowledgements and checks
per-agent sequences, counts and final values through quorum reads. Report both acknowledgement
latency and total time through verification. The [simulator](../tests/runtime/simulation.rs)
also exercises dropped, duplicated and delayed messages, partitions, elections and restarts.
Run it from the repository root with the toolchain and dependencies cached.

```sh
mkdir -p target/test-tmp
export TMPDIR="$PWD/target/test-tmp"
COLOSSAL_SEEDS=100 cargo test --release --offline --locked
```

The hardware trial requires **three named machines with separate storage**. Record each
CPU, memory, OS, filesystem, drive, network, build revision, client placement and seed. Run
one and eight partitions at 1, 4, 16 and 64 clients. Publish every trial, including failures.
Report client acknowledgement percentiles and run the [server timing trial](linux-checks.md#memory-under-load)
separately to locate delays. G3.2 requires p50/p99 within 1.5/4 ms on cloud hardware
or 100/250 µs on bare metal under light and heavy load. Investigate growing drain time
before quoting sustainable throughput.

## Before production

- Complete the [Linux checks](linux-checks.md) above. macOS is a development target.
- Track per-tenant request rates, process memory, storage sync stalls, snapshot creation
  and worker startup. Prove sustained operation at the intended deployment size.
- Add operator tooling for disputed calls, archive retention, revision migration and replay
  across execution profiles. A tool with an expiring key or no recovery contract needs a
  separate dispatch and reconciliation policy before it can run automatically.

## v1.1 product direction

Start after the kernel gates. Test one operation with a team that already runs agents.
Use an order cancellation spanning a warehouse and a storefront. Lose the first response,
change leaders, repeat the request from another conversation and hand the case to an operator.
Require evidence of the actual provider outcome and a clear next action when it remains unknown.

Ship a prebuilt controller for the first integration. Existing Python and TypeScript agents
should be able to call it over HTTP and keep their current tools. Keep Wasmtime for short,
isolated, versioned handlers when customers need custom policy. Do not require a Wasm port
for adoption. Defer another execution engine or a broad SDK until a real integration needs it.

Evaluate a versioned handler contract that commits state, commands and wait conditions together
and consumes each result in a later transaction. Test approval, cancellation and late receipts.
Connect the kernel's dispatch claim to an operator workflow for disputed writes. Require
reconciliation before authorizing a replacement. The pilot succeeds when an independent
team can recover its own disputed action and chooses to put a second workflow through the
same interface. Demand is still unverified.
