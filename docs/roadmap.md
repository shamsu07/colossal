# Roadmap

**0.1.0 is the first release, with all five freeze gates met. Stage 10 is in progress.** The [architecture](design/architecture.md)
defines the targets. The [production checklist](#before-production) also covers the operator
work needed for 1.0.0. The [measurements](measurements.md) come from three machines on AWS and from
one Mac.

## Freeze criteria

| Gate | Checked | Required before freeze |
|---|---|---|
| Commit latency | On [three AWS machines](measurements.md#three-machines-on-aws) with network disks, one to 64 clients on one and eight partitions. p99 is within G3.2's 4 ms up to 16 clients, and 3.7–5.1 ms with 64. p50 is within its 1.5 ms up to four, at the line with 16, and 1.67–1.88 ms with 64. We count those 64 as heavy load: each sends again as soon as it is answered, 31,700–36,200 commits a second in all. | Met for v1, which accepts the misses with 64 clients on network disks. Machines with local drives and bare metal wait until after v1, since we have neither. |
| Resource limits | [Budgets](limits.md) for work, histories, worker jobs, sockets, reads and snapshot transfers. At [full load](measurements.md#memory-at-full-load) on AWS, a node and its workers take 0.6 GiB with small events and up to 2.2 GiB with 1 MiB ones, and queues stay within their limits and drain. A follower [catches up](measurements.md#recovery-on-three-machines) on a partition with a full queue and on one with 1 GiB of state, during load. | Met for loads like these. A follower of a large partition that keeps logging over 256 MiB per copy waits until the load eases. |
| Trust boundaries | [Mutual TLS](transport.md), pinned peer IDs, client tenant checks, scoped retries and sandbox tests on macOS. The worker and gateway isolation drills pass on Linux 6.8, 6.12, 6.17 and 7.0. | Met for the [supported kernels](linux-checks.md#supported-kernels), Linux 6.8 and later on x86-64. |
| Failure recovery | Seeded faults, mixed-tenant load and abrupt full process restarts with checked counts. Five [power cuts](measurements.md#faults-and-recovery) on AWS, four during load, lost nothing. The recovered voter then had to take part, which found a slow reconnect that is now fixed. | Met for machines that keep their disks. |
| Data compatibility | [Backup and restore on AWS](measurements.md#backup-and-restore-on-aws): three stopped nodes, each restored on another machine, with every count right. The same from version 2 journals. Tests check that other journal and backup versions are refused, and agents bound to another execution profile. | Met for the [formats listed](storage.md#what-the-formats-support) on network disks. There is no conversion for other layouts and profiles. |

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
| 10. Scale and operations | Run a partitioned cluster over TCP, bound work, recover snapshots, verify histories and measure applied work. | [Three machines on AWS](measurements.md#three-machines-on-aws), and local checks. |

## Stage 10

The cluster works as [semantics](semantics.md) describes: partitions, retries, workers, external
calls, admission, recovery and offline replay. The freeze gates have their evidence. What remains is
the [production checklist](#before-production).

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

- Pass the [Linux checks](linux-checks.md) on the machines you deploy to. macOS is a development target.
- Track per-tenant request rates, process memory, storage sync stalls, snapshot creation
  and worker startup. Prove sustained operation at the intended deployment size.
- Add operator tooling for disputed calls, revision migration and replay across execution
  profiles. A tool with an expiring key or no recovery contract needs a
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
