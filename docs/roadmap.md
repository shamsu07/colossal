# Roadmap

**The next milestone is a measured v1 kernel.** Stages 1–9 and the local work in stage 10
have executable tests. Stage 10 remains open until the same workload passes on three named
machines with independent disks. The [architecture](design/architecture.md) describes the target.
The [measurements](measurements.md#shared-journal-and-verified-execution) describe what we have run.

## Stages

| Stage | Contract | Evidence |
|---|---|---|
| 1. Replay after eviction | Start a fresh Wasm instance and reconstruct the open invocation from its recorded steps. | [Replay](../tests/runtime/replay.rs) |
| 2. Survive restarts | Recover queued events, pending calls, received results and committed state. Keep the journal and its matching stores together. | [Recovery](../tests/runtime/recovery.rs) |
| 3. Many agents | Each agent handles one invocation at a time. A wait releases the worker and keeps the mailbox ordered. | [Runtime](../tests/runtime/main.rs) |
| 4. Deterministic steps | Meter guest instructions and host copies. Record time, random seed, results and outcomes, including steps with no output. | [Worker](../src/worker.rs) |
| 5. Messaging | Require a capability. Deliver a committed message or one bounce. Preserve order and deduplicate retries. | [Partitions](../tests/runtime/partitions.rs) |
| 6. External calls | Give a configured HTTP provider a stable idempotency key. Persist a response before relying on the continuation. | [Gateway](../tests/runtime/gateway.rs) |
| 7. Cost | Measure startup, execution, replay and memory for Rust and Go guests. | [Historical measurements](measurements.md) |
| 8. Replication | Recover committed work across leader replacement within a fixed Raft group. | [Replica](../src/replica.rs) and [simulation](../tests/runtime/simulation.rs) |
| 9. Isolation | Keep guest execution in tenant-specific workers. Keep credentials in the trusted node and tenant gateway. | [Isolation](../tests/runtime/isolation.rs) |
| 10. Scale and operations | Run a partitioned cluster over TCP, bound work, recover snapshots, verify histories and measure applied work. | Local checks pass. The [three-machine run](measurements.md#three-machine-procedure) is open. |

## Stage 10

### 1. Partitions and delivery

A fixed hash of the agent ID selects the partition. Every node holds every partition. Each
partition elects its own leader. More partitions allow independent leaders and do not add
storage capacity. Placement and membership are fixed.

The sender journals each message with the step that produced it. New delivery, periodic resend
and acknowledgement all stop at the committed sequence. A leader that loses its quorum cannot
send a speculative payload under a sequence its successor will reuse. The receiver journals
either admission or refusal before acknowledging. A refusal returns one bounce to the sender.
A new leader reconstructs the committed outbox and resends pending mail.

### 2. Network and retries

A leader serves after committing an entry in its term. The server ticks every 100 ms and
requests retransmission every ten ticks. The node batches each partition's writes into one
versioned write-ahead log. Partitions share a disk sync. Raft responses that depend on durability,
client receipts and external effects wait for the required persistence and application.

- A successful send acknowledges the input. The agent can still be waiting to execute it.
- `Client::state` waits for a fresh Raft quorum and local application through the read index.
  Reads in a batch share that round. A partition queues at most 1,024 reads. Local
  `Node::state` and `Runtime::state` expose committed state that can be stale.
- Persist your request ID before calling `Client::send_once` or `Client::grant_once`. Each
  partition remembers the latest 100,000 distinct keyed requests across both methods, including
  the original grant handle. A different request under the same ID is refused. After eviction
  the same ID can execute again. A different partition has a separate window.
- The TCP listener trusts its peers and clients. Use a private, trusted network. The protocol
  has no authentication, principal-scoped request IDs or authorization boundary.

### 3. Workers and calls

A fixed execution profile and the module bytes determine a SHA-256 revision. The first
journaled work for a registered agent binds its ID to that revision and tenant. Reopening
with a different binding fails. There is no in-place migration. A replacement worker retries
an interrupted job once with the same inputs and a fresh attempt ID. Repeated failure or
divergence stops execution and preserves the accepted event for recovery. A guest trap or
fuel exhaustion ends that invocation.

The server loads at most two jobs per available core across running and waiting work. It rotates
through partitions and ready agents. The worker queue accounts for time used per tenant.
Workers retire after 30 seconds idle. A startup handshake can block the node for up to two
seconds. Each run or replay step has a ten-second host deadline in addition to guest fuel.
Limits include 16 MiB per module, 64 MiB of guest linear memory, 4,096 outputs per step and
an 8 MiB encoded answer. The entire state and invocation history must fit a 64 MiB worker
request. Exceeding that last limit stops the worker path and needs operator intervention.

`kv_get` sees the invocation's own writes, including across waits. `Done` commits them. A
later trap discards them. Calls and messages released by an earlier committed step can already
have happened. An invocation blocks later events until it finishes. Applications must account
for both rules.

#### HTTP contract

Pass `--idempotent-endpoints FILE` before agent specifications on every node. Each line contains
four tab-separated fields in this order, with no header.

```text
1	amount	https://provider.example/amount	BEARER_TOKEN
```

Keep this file private and outside version control. Every node must agree on tenant, endpoint
name and provider. The guest sends a name followed by an optional newline and POST body.
The gateway uses HTTPS, allows plain HTTP on loopback for testing and refuses redirects.
Register only providers that deduplicate `Idempotency-Key` atomically and return the original
result for the entire recovery window. A crash after remote acceptance and before local
commit can cause another HTTP attempt. A stable key alone cannot prevent duplicate charges.

The gateway tracks queued, active and undrained calls by ID. Per node it admits 256 calls and
64 MiB of requests, with at most 64 active calls and 16 active per tenant. Each request or
result is limited to 8 MiB. Excess work waits by agent and call ID. On an ambiguous failure
the server records a pause and logs IDs for reconciliation. Once committed, the pause survives
restart and compaction. Trusted hosts can inspect `uncertain_call`, check the provider's
receipt and supply a verified result via `resume` and `propose`. This is an embedding API.
The TCP interface cannot resolve a disputed action.

For a provider without idempotency, a trusted embedder can use `Runtime::claim_call`.
Use a fresh token, propose the claim and wait for `Receipt::Committed(token)` before making
one submission. Never send on an unknown receipt. A crash after commitment can leave zero
or one physical submissions. The new leader keeps the call paused until it receives evidence.
This cannot revoke an earlier host's authority to send. Fence that host before authorizing
a replacement outside the runtime. The node CLI accepts only idempotent providers.

### 4. Admission

The leader charges the full message and a fixed 32-byte envelope before admitting input. Each
tenant has a 16 MiB allowance per partition for queued events and held mail. A full tenant
receives `Busy`. Results bypass the input allowance. Unregistered client targets are refused.
The lower-level runtime can still park records for agents registered later.

Inter-partition credit starts at 64 KiB per receiving tenant and updates on acknowledgement.
A sender probes for new credit every second. A held message that cannot fit at its sender
bounces. Bounces are never bounced again and can exceed the normal queue budget. This
allowance does not bound total process memory.

### 5. Storage and recovery

Back up a stopped node's `journal`, `journal.archive/` and `partition-*.store` files together.
Keep each node's identity, membership and partition depth fixed. The current format refuses
the old per-partition journals. **Do not start a fresh journal beside old stores or delete files
to force an upgrade.** There is no automatic migration. Preserve the old binary and complete
data directory for rollback.

The journal checks frame lengths and contents. It can discard an incomplete final frame.
A checksum failure requires repair from a known-good copy. A store records the journal identity,
group and applied index in the same redb transaction as the writes. The store must cover the
last local compaction and cannot lead the log. A missing required store fails startup. A shared
write failure stops the node.

Compaction syncs the store and archives trimmed entries before recording the snapshot.
A whole-file rewrite reclaims space once the journal is at least 64 MiB and at least twice
its live size. A snapshot sent to a lagging follower carries the state once, including when
forwarded by a new leader. Snapshot transfer still uses one frame.

### 6. Offline replay

Run `colossal replay DIR/journal DEPTH ID:TENANT:WASM ...` on a stopped copy. Supply the
original tenant and module. Replay runs the selected agents from recorded input and compares
the outcomes without invoking providers. Mismatched revisions are reported without executing
the replacement. A missing history, gap, divergence, unproven tail or zero executed steps gives
a nonzero exit. A persisted commit index can lag a live quorum. An unverified tail needs
independent evidence. A follower that installed a peer snapshot can lack earlier history.

### 7. Load and failure testing

The [load harness](../tests/runtime/network.rs) times input acknowledgements and checks
per-agent sequences, counts and final values through quorum reads. Report both acknowledgement
latency and total time through verification. The [simulator](../tests/runtime/simulation.rs)
also exercises dropped, duplicated and delayed messages, partitions, elections and restarts.
The release suite passed with seeds 0–19. Run it from the repository root with the
toolchain and dependencies cached.

```sh
mkdir -p target/test-tmp
export TMPDIR="$PWD/target/test-tmp"
COLOSSAL_SEEDS=20 cargo test --release --offline --locked
```

The remaining stage gate requires **three named machines with separate storage**. Record each
CPU, memory, OS, filesystem, drive, network, build revision, client placement and seed. Run
one and eight partitions at 1, 4, 16 and 64 clients. Publish every trial, including failures.
Compare acknowledgement latency against G3.2 in the design. Investigate growing drain time
before quoting sustainable throughput.

## Before production

- Authenticate clients and peers, enforce tenant authorization and scope retry keys to principals.
- Exercise Linux isolation, machine loss and restore from a complete backup. Test a migration
  before an existing deployment upgrades. macOS is a development target.
- Bound aggregate memory, histories and per-tenant rates. Stream large snapshots and measure
  stalls from sync, snapshot creation and worker startup. Test sustained mixed-tenant load.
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
