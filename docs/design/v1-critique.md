# Critique of the v1 draft

> Pointers in the "v2" column refer to decision IDs in `architecture.md`. Where the design changed later, the current (v3) decision is given.

Each finding names the v1 claim, says why it fails, and points to the v2 decision that replaces it.
Severity:

- **Fatal**: the mechanism cannot work as described.
- **Major**: it works, but it is the wrong mechanism or the wrong number for our tenets.
- **Gap**: something the design needs and does not mention.

Numbers marked † were checked against primary sources (`stress-tests.md`, Round 0).

---

## Fatal

### F1. "Suspend the Wasm state on I/O, extract dirty pages, resume elsewhere"

v1 assumes that suspending an agent mid-call and capturing its linear memory captures the agent.
It does not. When wasmtime suspends a call into async host code, the Wasm call stack lives on a
**native fiber stack** †. That stack holds return addresses, spilled locals and operand values,
and raw host pointers. None of it is in linear memory, and none of it can be serialized or moved
to another process. Dirty pages taken at that moment are a snapshot of the heap without the
stack. They cannot be resumed on another worker, after eviction, or after a crash.

**v2 (L1-D2):** execution is *stackless*. A step runs until the guest returns to the host. A
durability boundary only ever exists when the Wasm stack is empty. Async guests keep their
pending futures/promises/coroutines in linear memory.

### F2. "100% Strict Consistency (Exactly-Once Execution)"

When agents call external systems, exactly-once execution cannot be had (Two Generals). The FDB
epoch check fences the *commit*, not the *side effect*. Take a worker that is partitioned or
paused in GC. It keeps running, sends `POST /v1/charges`, and only then finds its commit rejected.
Meanwhile the new owner re-runs the same logic and charges the card a second time. Fencing only
stops a side effect when the resource that performs it checks the token †, and Stripe does not
check our epochs.

**v2 (L1/L2/L3 + L5):** we split the guarantee in two:

- **Exactly-once for things we control:** state transitions and agent-to-agent delivery.
- **Effects outside our control:** an *output-commit* rule (no effect is released before the step
  that requested it is durable) plus deterministic idempotency keys. External effects get one of
  two precise semantics:
  - at-least-once with deduplication (`idempotent`);
  - at-most-once, with `OutcomeUnknown` surfaced to the agent (`at_most_once`).

### F3. Dual writes across Redpanda, FoundationDB and NVMe

A step in v1 touches three independent systems:

1. It consumes a message from Redpanda (an offset).
2. It writes a delta blob to NVMe/Ceph.
3. It commits a pointer to FoundationDB.

The step may also produce messages back into Redpanda. Nothing commits these atomically. If the
worker crashes between any two of them, a message is either lost (offset committed, state not) or
processed twice (state committed, offset not), and outbound messages can be emitted for state that
never committed.

**v2 (L2/L3):** each partition has **one commit point**, its replicated journal. Consumption,
state transition, outbound messages and effect intents are all in a single journal record.
Everything else is derived from it: checkpoints, page store, indexes, telemetry.

### F4. Local NVMe as the "hot data plane", with an FDB pointer to it

FDB durably records a *path* to a file that lives on one machine's local disk. If that machine
dies, the metadata survives and points at nothing. That is durability loss presented as
consistency. Ceph would fix durability, but it adds milliseconds to every write, which conflicts
with the latency goal.

**v2 (L2/L3):** durability comes from the replicated journal. Checkpoints are caches that bound
replay. They have off-node copies so recovery time stays bounded, but correctness never depends
on them.

---

## Major

| # | v1 claim | Why it is wrong | v2 |
|---|---|---|---|
| M1 | Dirty tracking with `mprotect` or **MPK** | Three problems. (1) `mprotect` per page splits VMAs. (2) It is capped by `vm.max_map_count` †. (3) It takes `mmap_lock` for write, so every agent thread in the process serializes on it †, and each first write costs a signal round-trip. MPK cannot track dirty pages at all: it has 16 keys and gives per-thread access rights, not per-page write logs. That is a category error. | v3: the default profile needs **no dirty tracking** (L2-D0). The opt-in image profile uses deterministic card marking (L1-D6), which replaced v2.0's uffd-wp after [R1-A] |
| M2 | "Microscopic deltas (16KB) per yield" | Two problems. First, writing a delta at *every* yield puts value logging on the critical path. Second, the size assumption is false for interpreted guests: CPython writes refcounts on *reads* and its cycle GC writes object headers, so it dirties pages it only looks at †. JS engines dirty the nursery and mark state. | L2-D1: command logging. A step writes its *input*, which is usually already durable, plus about 64 B. Memory deltas go into asynchronous checkpoints, off the critical path. |
| M3 | Delta chains + background compaction for "O(1) reads" | A chain makes restore O(chain length). Compaction then becomes a write-amplification treadmill just to keep reads fast. | v3: no delta chains in the default profile (state is explicit KV). The image profile keeps a per-agent page map, so restore is O(private pages) at any history length (L2-D7) |
| M4 | An FDB micro-transaction per wake-up/commit | It puts a millisecond-scale consensus commit † on every step and makes FDB's write throughput the cluster's ceiling. That contradicts the sub-millisecond goal. | L3: FDB (or an equivalent CP store) only on the control plane, for partition epochs and loglet configs. No per-step transactions. |
| M5 | `tokio` multi-threaded work-stealing host | Work stealing moves agents between cores, which undoes cache affinity. All threads share one `mm`, so they contend on `mmap_lock` and every `madvise` causes TLB-shootdown IPIs †. They also share one 128 TiB address space, about 30K 4 GiB slots †. And the scheduler is non-deterministic, which makes simulation testing harder. | L1-D7: shard-per-core. One single-threaded executor process per core: no locks, no shootdown fan-out, its own address space, and a smaller blast radius. |
| M6 | "Memory still sitting in the node's L1 cache" | L1d is about 48 KiB; an agent's working set does not fit. The realistic claim is L2/L3 and NUMA-local DRAM affinity. | L6: affinity is per partition and per core, and the goal is stated in L2/L3 and NUMA terms. |
| M7 | Consistent hashing of partitions to nodes | Consistent hashing is for systems without a coordinator. A CP system already has a coordinator, so an explicit assignment table is better on every axis: exact balance, minimal moves, and fencing tied directly to the assignment epoch. | L6: explicit partition→core table, versioned by epoch |
| M8 | Secrets fetched into the same host process that runs untrusted Wasm | "Excluded from linear memory" is true, but it is not the threat. The threat is a sandbox escape, and wasmtime has had escape-class CVEs †. After one escape, the attacker can read every secret the process ever held. | L1-D7/L5: executor processes hold **no** secrets and have no internet egress. Credentials live only in a separate effect gateway. |
| M9 | "Returns only the sanitized response body" | "Sanitized" is not defined. The draft also leaves open several attacks: a confused deputy (the agent picks the URL and the host attaches credentials), header injection, cross-host redirects carrying credentials, and credentials echoed back in responses. | L5: capabilities bind credentials to a fixed origin and request schema. No cross-origin redirects. Responses are scrubbed for reflected secrets. |
| M10 | WASI as the host surface | The WASI surface is large (filesystem, clocks, random, sockets, HTTP), it is non-deterministic by default, and every function on it is attack surface. | L1-D3: a four-function host ABI. WASI becomes a deterministic *guest-side* shim linked into the module. |
| M11 | Tenet 4: "routing, scheduling, observability must be deterministic" | It aims determinism at the wrong thing. Correctness needs *state transitions* to be deterministic. Scheduling and routing cannot affect state, so they may be non-deterministic. "Lock-free" is also weaker than "unshared". | Tenet 4 sharpened (see DESIGN §1) |
| M12 | Agents hashed to Redpanda partitions, consumed by workers | A practical deployment has thousands of partitions † for millions of agents. If a partition is consumed sequentially, one slow agent blocks every agent behind it. If agents run concurrently, offset commits need watermarks, and duplicates on recovery need per-agent dedup. The draft does neither. | L3/L4: virtual partitions, with a per-agent cursor inside the partition journal |
| M13 | 100% trace fidelity by *recording* syscalls | Under deterministic execution the journal already *is* a complete trace: any step can be re-executed bit-exactly. Recording internals duplicates that, and per-tokio-thread buffers interleave agents anyway. | L7: replay-based time-travel debugging, plus a flight recorder for non-deterministic infrastructure facts only |
| M14 | "~50µs instantiation" as the headline number | With a pooling allocator and CoW, instantiation is single-digit µs †. Either way it is the wrong number to headline: wake latency is dominated by *state restore* (private pages + journal suffix), not instantiation. | L1/L2 physics budgets |
| M15 | "Warm NVMe wake-up 100–500 µs" with an FDB metadata commit on the path | An FDB transaction alone costs about as much as the whole budget †. | L2: wake needs no consensus round-trip. Ownership is already established for the partition. |
| M16 | LRU eviction at an 85% threshold | A single threshold causes eviction storms. LRU also ignores size and *why* an agent is idle: an agent waiting 20 s on an LLM call is the best eviction candidate, and we know when it will wake. | v3 L6-D3: default-profile eviction drops the instance and writes nothing. Image-profile eviction must pay back its checkpoint writes [R3-B1] |
| M17 | The layer order | Messaging (v1 L3) depends on storage (v1 L4), and scheduling affinity (v1 L6) defines ownership, which is a *correctness* concern. The stack is not bottom-up. | DESIGN §2: the stack re-derived by dependency |

---

## Gaps (absent from v1)

| # | Missing | Why it matters | v2 |
|---|---|---|---|
| G1 | Agent code upgrades over existing state | A recompiled binary moves its static data, so an old memory image is not valid under new code. | L2-D6 |
| G2 | Determinism contract | Replay, failover and debugging all depend on it. | L1-D4 |
| G3 | CPU, memory and output budgets; runaway agents | A hostile agent can monopolize a core. | L1-D5 |
| G4 | Flow control and backpressure | Unbounded inboxes are a DoS vector between hostile agents. | L4 |
| G5 | Durable timers | Agents need to wake on time, not only on messages. | L4 |
| G6 | Ingress | v1 never says how external clients invoke agents, or with what idempotency. | L4 |
| G7 | Journal retention and trimming | Without trimming, logs grow forever. With it, trimming must not overtake checkpoints. | L2-D5 / L3 |
| G8 | Failure detection and the failover protocol | Split-brain prevention is claimed but not specified. | L3 |
| G9 | Microarchitectural side channels between co-resident hostile agents | Spectre-class leaks inside one address space. | L1-D4 (no time source inside a step) + L6 tenant placement |
| G10 | How the system itself is tested | CP claims are worthless unless they are tested under fault injection. | Cross-cutting: deterministic simulation testing (DESIGN §1, tenet 4) |
