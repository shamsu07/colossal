# Architecture Specification v3: Hyper-Dense Deterministic Agent Runtime

Status: **draft v3.0, built bottom-up and stress-tested in four rounds.** Thirteen adversarial
reviewers and fact-checkers took part. The layers are designed; none is *frozen*. A layer freezes
only when its falsification gates pass. Appendix A gives the order to run them in.

Companion documents:

- `v1-draft.md`: the original draft, kept verbatim.
- `v1-critique.md`: why v1 failed.
- `stress-tests.md`: every attack, its verdict and the change it forced. A bracketed ID such
  as [R2-A1] points into that file.

## Revision history

| Rev | What changed |
|---|---|
| v2.0 | Re-derived from the v1 critique. |
| v2.1 | Round 1 (L1–L2). (1) Wall-clock budgets → deterministic gas. (2) uffd-wp dirty tracking → card marking. (3) A trusted broker plus untrusted compute processes per trust domain. (4) The "no time source" claim retracted. (5) Quiescent-point upgrades. |
| v2.2 | Round 2 (L3–L4). (6) Sealable loglets → controller-driven multi-Raft. (7) C-lists → MAC'd capability tokens. Also: per-tenant encryption, dedup through DecideOnce, host-minted ids. |
| **v3.0** | Round 3 (L5–L7 + the whole system). **(8) The state model is reversed.** Agents now keep explicit, journaled key-value state, and their instances live only for the length of one invocation ("E-actors"). Heap persistence becomes an opt-in *image profile*. The reasons: NAND endurance, eviction cost, upgrade convergence and recovery storms (L2-D0). Also: commit certificates and signed results at the gateway, one gateway per trust domain, information-flow labels, escrow budgets, and seven deletions (Appendix C). |
| v3.1 | L3-D1: groups elect their own leaders with pre-vote and check-quorum, as etcd and TiKV run Raft. The controller steers leadership by leader transfer instead of deciding every election. |

---

## 0. How to read this document

Every layer has the same parts:

1. **Contract**: the only thing the layers above may rely on.
2. **Decisions**: each with the alternatives considered and the reason they lost.
3. **Physics budget**: costs in hardware units.
4. **Exported constraints**: obligations on the layers above, including the SDKs.
5. **Falsification gates.**
6. **Risks.**

Two environments appear in the budgets. **Bare metal** (x86-64, PLP NVMe, a ≤ 50 µs fabric) is the
target. **Cloud** is a degraded mode; there, every latency is 5–20× worse [R0-C].

---

## 1. Philosophy

1. **Physics over legacy.** Every mechanism is justified by a cost model in hardware units, and
   every number that matters has a gate that could falsify it. We persist *information*, not the
   memory layout of a language runtime (L2-D0).
2. **CP over AP, stated precisely.**
   - *Consistency safety never depends on clocks or timeouts.* Authorization, retention and retry
     policies may be time-based [R3-C9].
   - Agent state transitions happen exactly once.
   - Agent-to-agent delivery is exactly-once *in effect*: release is at least once, every output
     has a stable identity, and every receiver deduplicates on it.
   - Effects on systems we do not control get explicitly chosen semantics (L5), and any outcome we
     cannot know is reported as `OutcomeUnknown`, never as a guess.
3. **Zero trust by default.**
   - Agents are mutually hostile.
   - A process that runs untrusted code holds no secrets, has no network route and cannot write
     the journal.
   - The host surface is five functions.
   - Microarchitectural isolation comes from **process boundaries per trust domain**. Hiding clocks
     only coarsens timing.
   - *Fault model:* crash-stop for correctness. A compromised node gains the authority and the data
     of the partitions it currently **owns**, and of those it is auditing or attesting, for the
     length of that release. Replica copies are AEAD-encrypted and MAC-chained.
4. **Determinism where it buys correctness, no sharing where it buys speed.**
   - An invocation's outputs, including whether it aborted, are a pure function of (profile, state
     at invocation start, the invocation's inputs).
   - Infrastructure decisions, such as scheduling, placement, batching and memory pressure, may
     delay a step but can never change its outcome.
   - Data structures are single-owner.
   - The host is deterministically simulable.
5. **One commit point.** Each partition has exactly one source of truth: its Raft log, replicated
   on every replica together with the state machine applied from it. Everything else is derived.
6. **Constraints flow upward.** A lower layer publishes constraints, and the layers above (in the
   end, the SDKs) must conform to them.

---

## 2. The layer stack, re-derived by dependency

```
 L7  Observability ........ replay within retention, flight recorder, auditor (uses L1–L6)
 L6  Placement & tiering .. leaders, residency, admission, tiers              (uses L1–L5)
 L5  Effects & capabilities  gateway, effect classes, credentials, IFC         (uses L1–L4)
 L4  Messaging ............ DecideOnce channels, capabilities, timers, ingress (uses L1–L3)
 L3  Replication & ownership  multi-Raft partitions, keys, failover            (uses L1–L2)
 L2  Durable state ........ journal, explicit KV state, invocation replay      (uses L1)
 L1  Execution ............ deterministic stackless steps in a Wasm sandbox    (uses hardware/OS)
```

**Platform assumptions**

- **CPU:** x86-64 is Tier 1. arm64 is Tier 2, following wasmtime's own tiering and its 2026 aarch64
  miscompile CVEs [R0-A].
- **OS:** Linux with 4 KiB pages and a user address space of at least 47 bits.
- **Kernel settings:** no swap, KSM off, THP off for anonymous slot memory.
- **Storage:** enterprise NVMe with power-loss protection (PLP). The journal and the state store sit
  on separate drives.
- **Isolation hardware:** Intel RDT (or an equivalent) to partition cache and memory bandwidth.

---

## L1. Execution: steps and invocations

### L1 Contract

```
step(instance, input, ctx) → (outputs[], status)
  instance : fresh from the template at invocation start, or the same invocation's warm instance
  input    ∈ { Event, Resume(result | reply | kv_page), Continue, Aborted }
  ctx      = { seed?, kv view, handle table, quota counters, taint }     -- all derived from the journal
  outputs  : typed records { KvPut, KvDel, Send, Effect, SetTimer, Reply, Log, Done }
  status   ∈ { IDLE (awaiting), YIELD, DONE, EXIT } | Aborted(Trap | Gas | Stack)
```

An **invocation** is the sequence of steps that handles one external input, from its first step to
`DONE`.

- **Deterministic.** The same profile, `ctx` and input always produce bit-identical outputs and
  status. `ctx` is no longer hidden host state [R3-C5].
- **The instance is a cache.** Any step of an invocation can be re-derived by replaying that
  invocation's journaled steps on a fresh instance, so a warm instance and a replayed one are
  indistinguishable. **Nothing in linear memory outlives an invocation**, except in the opt-in
  image profile (L2-D7).
- **Atomic.** An `Aborted` step discards its outputs and invalidates the instance.
- **Isolated.** A step can read and write only its own memory. Everything else goes through the
  five host functions.
- **Bounded.** Deterministic gas, metered stack depth, a maximum memory size and an output quota.
- **Quiescent at every step boundary.** The Wasm stack is empty.

**HostFault is not an outcome.** If the host cannot complete a step, the step is discarded with no
record and retried. Repeated HostFaults on the same input quarantine that input, which affects
liveness only [R3-C(d)].

**Determinism is defined relative to a profile:**

```
profile_id = H(module, shim, instrumentation, engine build+config, limits, gas table, template hash)
```

### L1 Decisions

**L1-D1: The isolation unit is a core Wasm module** (wasm32, one linear memory) on wasmtime /
Cranelift, compiled ahead of time.

- **Rejected units:**
  - microVMs, for millisecond restores and non-determinism;
  - V8 isolates, whose GC heap isn't flat bytes;
  - native code with seccomp, which gives neither memory safety nor determinism;
  - the Component Model at run time, whose host-side tables can't be serialized and whose trusted
    lift/lower path had a critical CVE in 2026 [R0-A, R1-D-steel];
  - wasm64, which pays for bounds checks.
- **Forbidden features:**
  - threads and atomics;
  - memory64;
  - multi-memory in guest code (the instrumentation pass may add one);
  - WasmGC;
  - stack switching;
  - relaxed SIMD.
- **Structural limits:** function size, locals, `br_table` targets, module size and data segments
  are all capped. Oversized constructs were the trigger for the 2026 Cranelift escape CVEs
  [R1-C6].

**L1-D2: Steps are stackless.**

- The guest runs its own event loop and returns `IDLE`, `YIELD`, `DONE` or `EXIT`. Pending
  futures live in linear memory.
- An await means "emit an output, then return `IDLE`".
- Fibers exist only to time-slice steps for fairness, using the gas counter. Nothing ever reads,
  evicts or discards a slot while a step is mid-slice.
- `YIELD` is **not** a durability point. A Continue → YIELD step with no outputs leaves no record
  [R3-C11].

**L1-D3: The host ABI is five functions.**

```
imports  rt.emit(kind, ptr, len) -> i32      ; append an output record; quota errors are deterministic (from ctx)
         rt.random(ptr, len)                 ; ChaCha20 stream from this step's 32 B seed (journaled)
         rt.now() -> i64                     ; the input's timestamp (stamped by the owner, quantized)
         rt.kv_get(key_ptr, key_len, buf, cap) -> i64   ; read from the invocation's kv view; or MISS
         rt.discard(ptr, len)                ; 4 KiB-granular range now reads as zero
exports  memory, agent_buffer(len), agent_step(len), agent_init()
```

- **One step** is `agent_buffer`, then a copy, then `agent_step`, all under one gas budget and with
  one outcome.
- **The kv view** is the agent's committed state at invocation start, overlaid with the writes this
  invocation has already made.
  - The broker maps it read-only into the compute process.
  - A `MISS` (a page not yet mapped) ends the step with `IDLE`, and the host resumes it with
    `Resume(kv_page)`.
  - Because the view is a pure function of the journal, KV reads are **not** journaled.
- **The WASI shim** is linked statically with `wasm-ld` (reactor model). It has a virtual clock
  (`max(prev, event_ts) + offset`, plus 1 ns per read), makes `poll_oneoff` advance the clock, and
  provides a read-only in-memory filesystem. `proc_exit` becomes an exception-handling tag that
  returns `EXIT` [R1-D7, R1-D11].
- **Aborts are visible.** After an aborted step, the next step receives `Aborted{step_seq, reason}`
  [R1-D8].

**L1-D4: The determinism contract.**

- **Floating point:** NaN canonicalization is on, relaxed SIMD is off, and G1.3 runs a NaN-payload
  corpus.
- **Gas and stack** are metered by our own instrumentation pass, whose cost table is part of the
  profile. Wasmtime's fuel is not used, because its costs change between versions [R0-A].
- **`memory.grow` returns −1 only** when the request exceeds the configured maximum. Any other
  failure is a HostFault [R1-B3].
- **Outcome rule:** every outcome, `Aborted` included, is re-derived on replay and verified against
  the record. HostFault is never recorded.
- **Template build semantics:** seed = 0, `rt.now` = 0, `rt.emit` traps, and drawing any entropy
  fails the build [R1-D6].
- **Time.** The owner stamps `ts` once, when it appends the input (L3-D5).
  - Cross-domain delivery adds a fixed delay (L4-D4).
  - **No in-step timer exists.**
  - Isolation does not depend on any of this [R1-C1, R2-C10].
- **Determinism horizon:** one invocation, for the default profile. For the image profile, it is the
  agent's whole history since its last checkpoint.

**L1-D5: Budgets, rate control, aborts.**

| Budget | Mechanism | On exhaustion |
|---|---|---|
| Gas per step and per invocation | Instrumentation counter | `Aborted(Gas)` |
| Stack | Deterministic metering | `Aborted(Stack)` |
| Memory | Configured maximum | `memory.grow` returns −1 |
| Outputs, handles, timers | Quotas computed from `ctx` | Deterministic `rt.emit` error |
| Wall clock | Watchdog (backstop only) | HostFault, then quarantine of the input on repeat |

**Rate control never changes an outcome.** Per-tenant buckets delay *admission* only. They cover
broker-measured CPU-ns, gas/s, journal bytes/s, RAM, state bytes and wake I/O. Admission is metered
in measured CPU-ns as well as gas, so a step that is cheap in gas but slow in wall time still pays
[R3-C(d)(ii)].

**L1-D6: Templates and instances.**

- **One template per (trust domain, platform image).** A large package gets its own template only
  when it pays for itself in RAM [R2-B4].
- **How a template is built:**
  1. A sandboxed builder runs `agent_init` (Wizer), with gas and RAM limits.
  2. A *separate process that has never run guest code* compiles the **re-validated** Wasm
     snapshot into `.cwasm` [R3-C(d)(iii)].
  3. Two independent reproducible builds must agree bit for bit.
  4. The `.cwasm` file goes on fs-verity, owned by a different UID.
- **Loading:** `Module::deserialize_file` CoW-maps the page cache. Frames are shared only within a
  trust domain, never across domains [R1-C4].
- **Instances:**
  - **Pooling slots** use a full 4 GiB reservation plus a 32 MiB guard; shrinking these led to a
    CVE [R0-A].
  - **Slots are affine to one template.**
  - **Instantiation** costs about 5 µs per invocation.
  - **Reset after `DONE`** drops the private pages with `MADV_DONTNEED`, which reverts the slot to
    its template.
- **Template seal sequence:** warm up, run GC, immortalize, freeze, seal the allocators [R1-D3].
  In the default profile this is only a *RAM* optimization, shrinking private pages during an
  invocation; correctness does not depend on it.
- **Card marking** (512 B cards in an instrumentation-private memory) is compiled in **only for the
  image profile** (L2-D7).
- **Tables** are rewritten into an authoritative index mirror plus an immutable table of all
  functions [R1-C7].

**L1-D7: Process model.**

- **Brokers:**
  - run on **dedicated cores** (2–4 per node, each serving 16–32 compute cores) and are trusted;
  - own the journal, keys and io_uring;
  - draw seeds;
  - accept a step result only for the (agent, step) they dispatched [R1-C5, R2-B3].
- **Compute processes:**
  - one per (core, trust domain);
  - no io_uring, no network, no secrets;
  - seccomp plus Landlock;
  - one RDT class each.
- **Switching** between compute processes on a core issues IBPB + VERW + an L1D flush. SMT siblings
  never run different domains.
- **Trust domains.** A trust domain is a tenant by default.
  - Code an agent did not ship (LLM-generated code) runs in a **sandbox agent**: a short-lived child
    on a minimal profile (template ≤ 8 MB), in its own domain and process [R3-B6].
  - There is no shared MPK tier [R3-C].

### L1 Physics budget (bare metal)

| Operation | Budget |
|---|---|
| Fresh instance per invocation | ≤ 10 µs (about 5 µs measured) [R0-A] |
| Step entry/exit plus the broker ring | ≈ 0.3 µs |
| Instrumentation (gas + stack) | ≤ 10% (G1.5). The image profile adds cards, for ≤ 12% total |
| `rt.kv_get` hit | ≈ 50–100 ns plus the copy |
| IBPB-class domain switch | 2–10 µs, amortized by per-domain batching (≤ 1% of a core) [R2-B] |
| Private RAM per *running* invocation | Pages touched by that invocation, released at `DONE` |

### L1 Exported constraints

1. **SDKs are async-only.**
   - Python: a custom stackless loop. Rust: an in-guest executor. JS: the job queue drained per
     step.
   - Guest-side Asyncify is allowed for compiled guests [R1-D2, R1-D10].
2. **Durable state is explicit.**
   - It goes through the SDK's KV API. Module globals and the heap reset at every invocation, and
     the SDK must make that obvious.
   - A blocking-looking `await` inside an invocation is fine, because it replays.
3. **Invocations should be short.**
   - Waits measured in hours or days (approvals, distant timers) must use **durable-await**: end the
     invocation and store a named continuation in KV.
   - A long computation is split into several invocations, using messages to self [R3-C11].
4. **Every invocation reseeds the guest PRNGs** from `rt.random`. Hash seeds are per trust domain,
   and JSON decoders cap the number of keys per object.
5. **`rt.random` is not secret-grade against the infrastructure**, because its seeds are journaled.
6. **Native extensions come only through the platform image.** Agent code ships as data.
7. **Untrusted code runs only in sandbox agents.**

### L1 Falsification gates

| Gate | Pass criterion |
|---|---|
| G1.1 | Fresh-instance p99 ≤ 10 µs |
| G1.2 | Card correctness for the image profile: across 10⁸ random store, bulk-operation and discard sequences, the dirty set from cards is a superset of the pages that actually changed |
| G1.3 | Differential determinism: 10⁹ fuzzed steps × 2 engine builds × 2 architectures, including the NaN corpus and the Pulley interpreter, produce **zero** mismatches |
| G1.4 | A reference Python invocation (parse 20 KB of LLM JSON, update history, emit a prompt) has ≤ 4 MiB of private pages at peak, and ≤ 1 MiB with the seal sequence |
| G1.5 | Gas and stack instrumentation cost ≤ 10% on pyperformance running under CPython-wasm |
| G1.6 | 32K resident slots per process, with per-slot overhead ≤ 150 KiB |
| G1.7 | Page-table bytes per running Python invocation ≤ 64 KiB |
| G1.8 | Escape drill: from a compromised compute process, no journal append, no result accepted for an undispatched step, no socket, no read of another domain |
| G1.9 | Template RAM ≤ 15% of the node, failover headroom included, at the reference domain mix |

### L1 Risks

- **The instrumentation pass carries correctness and security.** It is kept small and statically
  verified, its version is part of the profile, and G1.2 and G1.3 test it.
- **CPython's per-invocation instantiation and decode cost** for agents with large hot state. G1.4
  measures it, and L2-D4 exists to bound it.

---

## L2. Durable state (single node)

### L2 Contract

- **Typed records.** `append(record) → LSN` stores typed records defined by L2–L5. LSN equals the
  Raft index once L3 replicates the log [R3-C10, R3-C13].
- **Explicit state.** An agent's **state** is the deterministic fold of the `KvPut`/`KvDel` records
  from its committed invocations, applied atomically when an invocation reaches `DONE`.
- **Replay.** `materialize(agent, invocation)` rebuilds an in-flight invocation's instance by
  replaying its journaled steps. The result is bit-exact, or the failure is detected.
- **State machine.** Partition state (agent table, outboxes, timers, effects, dedup tables,
  c-lists, taint) is a deterministic fold of record *metadata*. Recovering it runs no Wasm.

### L2 Decisions

**L2-D0: Explicit state ("E-actors") is the default. Heap persistence is an opt-in profile.**

This is reversal #8. v2 persisted the heap image. The decision is made on L2's own physics:
*persist information, not runtime churn.*

| Criterion | Heap image (v2) | Explicit state (v3 default) |
|---|---|---|
| Bytes persisted per state change | Interpreter churn: 0.25–1 MiB dirtied per step for QuickJS and CPython [R0-B], checkpointed | The KB of application state that actually changed |
| NAND per hot agent | 11.6 KB/s, or about 57 KB/s with effect-aware eviction, which caps a node at about 3–15K hot agents [R2-B, R3-B1] | ≈ journaled bytes × R × WA; about 3–6 KB/s for the reference LLM agent (estimate; G2.7) |
| Evicting an idle agent | Writes a checkpoint (NAND) | **Drops the instance; writes nothing** |
| Failover recovery | Replays up to τ of every hot agent's heap. About 40× over G3.5 [R3-C7] | The Raft state machine is already on every replica. Only in-flight invocations replay |
| Determinism horizon | The agent's lifetime since its last checkpoint | One invocation |
| Platform patch convergence | Weeks; nodes end up carrying N−3 [R3-B8] | Minutes: the next invocation takes the new profile |
| Divergence blast radius | The image is poisoned | One invocation |
| Machinery needed | Card marking, page store, seal sequence, CPython/JS GC patches, HashPoints, abort rebuild, output elision | None of these in the default profile |
| Costs it pays | — | State is decoded per invocation (lazily, only what is touched). Long await chains pay O(n²) in replay. Live heaps can't be expressed |

- **Why decoding cost is acceptable.** An LLM agent serializes its whole context into every prompt
  anyway, so decoding the part of state it touches is the same order of work [R3-C4].
- **The image profile.** REPL-class agents need heap persistence: code interpreters, loaded indexes,
  unpicklable live objects. They opt in to the **image profile** (L2-D7), in their own trust domains,
  where its machinery pays for itself.

**L2-D1: Command logging within invocations.**

```
StepRecord { agent, inv_id, step_seq, input_ref, seed?, outcome, gas_used, cpu_ns, out_hash, outputs[] }
Done       { agent, inv_id }          -- applies the invocation's staged KV writes atomically
```

- **Staging.** An invocation's KV writes are journaled step by step, but they stay *staged* until
  `Done`, so reads inside the invocation see the base state plus the staged writes.
- **Aborts.**
  - An invocation that aborts deterministically (a trap that recurs on replay) discards its staged
    writes, and the agent receives `InvocationFailed`.
  - Effects and sends that were already released stay released. They are external, and sagas
    compensate for them.
- **Replaying an in-flight invocation:**
  1. Start a fresh instance.
  2. Take the kv view at the invocation's start.
  3. Re-execute every step, feeding the journaled inputs, and check `out_hash`.
  4. Finish within a watchdog of k × the recorded gas.
- **The instance is dropped whenever waiting is more expensive than replaying.**
  - Keep the instance when (expected wait × RAM cost) < (replay CPU × CPU cost).
  - Otherwise drop it, which writes nothing (L6-D3).
  - Long await chains inside one invocation therefore stay warm or get split into several
    invocations; the SDK's lint flags chains of more than N awaits.

**L2-D2: Journal format and durability.**

- **Records** are typed and versioned. LSN = the Raft index of the partition's group.
- **Group commit** uses natural batching: flush whenever nothing is in flight.
- **Storage:** one shared WAL per broker multiplexes all of its groups, on pre-zeroed segments or a
  raw namespace.
- **Release** follows the contiguous commit index.
- **Fail-stop.** An I/O error on a broker's WAL fail-stops **that broker**, and every group it
  leads fails over [R3-C10].
- **Big outputs** (LLM prompts) are delta-encoded against the previous output on the same channel
  (`zstd --patch-from`). This replaces v2's output elision, which is deleted [R3-C8].
- **Confidentiality and integrity:** records carry per-tenant AEAD and a chained MAC (L3-D7).

**L2-D3: Verification and divergence.**

- **Per-step check.** Every replayed step must reproduce its recorded outcome and `out_hash`.
- **Attribution and triage** [R3-B2]:
  - Divergence is attributed to **(tenant, package, platform image, engine, arch, executing core)**.
  - It is then re-executed on two other machines. If both agree with each other, the core is
    suspect, and it is drained once it has hits from ≥ 2 tenants.
  - If they don't agree, the (tenant, package) is quarantined.
  - Escalation to the platform image requires reproduction in ≥ m tenants. Even then, the affected
    agents are pinned to N−1 rather than stopped.
- **Recovery.** A tenant-authorized **rebase** abandons the diverged invocation and re-delivers its
  input.

**L2-D4: The state store.**

- **What it is.** The partition's state machine, applied from the committed log on **every replica**.
  - Keys are `HMAC_K(agent, key)`, deterministic so that overwrites can be applied.
  - Values are AEAD ciphertext.
  - Followers therefore apply state they cannot read [R2-C2].
- **Layout:** an LSM with key/value separation (WiscKey style), so that append-heavy values such as
  conversation history are written about once. Write amplification ≈ 1.5 for values (G2.4).
- **Quotas:**
  - Per-agent state bytes fall under the tenant's *state bytes* budget.
  - Values have a size cap. Larger blobs go through an object-store capability (L5), referenced by
    content hash.
- **Lazy loading.** The kv view is mapped one page at a time, so an invocation decodes only what
  it touches.

**L2-D5: Trim and retention.**

- **Log compaction** works as in standard Raft. Once the state machine has a snapshot, the log
  behind it can be compacted, and the state machine lives on all R replicas.
- **Retention.** A per-tenant **retention class** (default 7 days) keeps a log archive for time
  travel (L7). It is stored on the page-store drive and then in the overflow tier [R3-B7].
- **In-flight records.** Records of an in-flight invocation are never compacted.

**L2-D6: Upgrades.**

- **Default profile.** New invocations use the new profile, and in-flight invocations finish on the
  old one. Old profiles are retained until no in-flight invocation needs them, which takes minutes,
  because long waits are durable-awaits rather than invocations.
- **State schema migration** is SDK-level, using versioned KV schemas.
- **Image-profile agents.**
  - Engine-only changes need just a checkpoint barrier.
  - Binary changes go through quiescent state transfer (v2.1's rules).
  - `UpgradeForced` arrives at 14 days and surfaces `OutcomeUnknown` for committed `Attempt`s.
- **Convergence SLO:** 99% of invocations on the new profile within 1 hour, and image agents within
  24 hours (G2.8).

**L2-D7: The image profile (opt-in, for REPL-class agents).**

Everything v2.2 designed for heap persistence lives here:

- Card-marked dirty tracking with generations.
- Command logging across invocations.
- Checkpoints: incremental card runs plus full checkpoints, verified chains, and a **whole-image hash
  independent of the cards** that trim requires [R3-C4].
- The τ policy (200 ms of gas).
- A log-structured page store.
- The seal sequence.
- The CPython immortalization and JS GC patches.
- Quiescent upgrades.

Image checkpoints that become the truth after trim are held at **R = 3**. Image agents run only in
their own trust domains and, preferably, on dedicated nodes, so their NAND and RAM economics never
touch default-profile agents. Their eviction follows the break-even rule in L6-D3.

### L2 Physics budget (bare metal)

| Item | Budget |
|---|---|
| Critical-path bytes per step | Input + outputs (prompts delta-encoded) + KV deltas + ≈ 64 B of framing |
| NAND per hot default agent | ≈ (journal B/s × 3 + value B/s × 3 × 1.5); about 3–6 KB/s for the reference agent (estimate) |
| Invocation start | ≈ 5 µs instance + mapping the kv view pages that are touched |
| Replaying an in-flight invocation | Its steps' CPU; it is never a storm, because only in-flight invocations replay |
| Image-profile agent | v2.2 numbers: 10–57 KB/s NAND depending on eviction (R3-B1), hence the dedicated domains |

### L2 Exported constraints

1. Everything a guest observes is either journaled or derived from the journal.
2. SDKs provide a KV API, durable-await, sagas for multi-agent atomicity, versioned state schemas,
   and an await-chain lint.
3. Replay CPU is billed to the tenant.

### L2 Falsification gates

| Gate | Pass criterion |
|---|---|
| G2.1 | Media bytes per step ≤ input + outputs + KV deltas + 256 B |
| G2.2 | Invocation start p99 ≤ 1 ms for 64 KiB of touched state, including decode |
| G2.3 | Under deterministic simulation (crash at every I/O, torn writes, bit flips, reordered completions), materializing an invocation is bit-exact or detected 100% of the time |
| G2.4 | State-store value write amplification ≤ 2× on a 24 h trace |
| G2.5 | Replaying an in-flight invocation p99 ≤ its original CPU × 1.2 + 1 ms |
| G2.7 | Measured NAND per hot agent is within 20% of the formula, ≤ 1 DWPD at the stated density. **This gate decides the density claim** |
| G2.8 | Patch convergence: 99% of invocations on the new profile within 1 h, image agents within 24 h |

### L2 Risks

- **Workloads with many awaits.** If real agent loops chain dozens of awaits inside one invocation,
  replay becomes O(n²). Mitigations: keep the instance warm during short waits (L6-D3), and the
  SDK's lint. G2.5 measures it.
- **The image profile is still the riskiest code in the system.** It is confined, gated and
  optional.

---

## L3. Replication & ownership

### L3 Contract

**Partitions and ownership**

- **Partition key.** A partition is `(tenant, domain class, prefix_d(H_kt(agent_id)))`. It is an
  extendible-hash bucket with a local depth, a hash keyed per tenant, and capped split and merge
  rates [R2-B9, R2-C8, R3-C12].
- **One partition is one Raft group**, with R = 3. The owner is the leader, which the controller
  steers onto it (L3-D1), and the epoch is the Raft term.
- **State.** The state machine (KV state, partition state) is applied on every replica as
  ciphertext, and only the leader decrypts it.

**Commitment and release**

- **Committed** means Raft-committed, and *output commit* holds: an output is released only after
  its record and everything before it are committed.
- **Zombie impotence.** A deposed leader can never commit anything again.
- **Released at least once; effective once.** Every committed output is released at least once,
  under a stable id. Receivers deduplicate on that id.
- **Recovery.** Recovering a partition runs no Wasm. Agents that were mid-invocation re-materialize
  lazily, when their next input arrives.

**Time and faults**

- **Time** is bounded and monotonic along the partition's lineage (L3-D5).
- **Fault model:** as stated in tenet 3.

### L3 Decisions

**L3-D1: Multi-Raft, with leadership steered by the controller** [R2-A-steel, amended in v3.1].

- **Leadership.**
  - Each group elects its own leader, as etcd and TiKV run Raft. Pre-vote keeps a replica that
    can't win, such as one returning from a partition, from deposing a leader. Check-quorum makes
    a leader cut off from its majority step down, and makes followers that hear from their leader
    refuse to vote for another.
  - The controller moves leadership, onto the owner or off a sick broker, by leader transfer
    (TimeoutNow), as TiKV's placement driver does. A controller outage costs no failover.
  - Raft's vote rule guarantees leader completeness.
  - v2.2 had the controller designate every leader, to avoid election storms. Pre-vote and
    check-quorum are the proven answer to those, and designated leaders made the controller the
    failure detector for every group, on the failover path.
- **Efficiency.**
  - Leader = owner broker.
  - Groups are quiescent when idle.
  - Heartbeats are coalesced per node pair.
  - One shared WAL per broker, in the style of TiKV's raft-engine.
- **Rejected alternatives:**
  - v2.1's sealable loglets: correct only once a durable seal, enforced prefixes, (epoch, pos) and
    state transfer are added, which is Vertical Paxos II without its proof [R2-A3/A4];
  - Redpanda/Kafka;
  - FDB as the log.

**L3-D2: The control plane.**

- **FoundationDB** holds placement, tenant hash keys, local depths and membership. It is written
  only on reconfiguration.
- **A key service** mints and releases:
  - per-(partition, term) MAC keys;
  - per-follower ack keys, used for commit certificates (L5-D1);
  - per-tenant data keys.
- **Who receives keys:** the current leader, plus time-bounded releases to auditors and attestors.
- **Neither service is on the step path.**

**L3-D3: Failure handling affects liveness only.**

- **Detection** takes ≤ 3 s. Gray failures are attributed to a tenant, which is throttled rather
  than the broker being failed over [R2-C8].
- **On partition** (CP): an isolated leader stops.

**L3-D4: Failover.**

- **The new leader is any up-to-date replica.** It already holds the full state machine, so it needs
  only a key fetch (milliseconds).
- **There is no replay storm.** Only invocations that were in flight when the leader died re-run,
  each on its next input.
- **Successor spread.** It mattered only for image-profile checkpoints and now applies to that
  profile only [R3-C7].
- **Re-replication** runs below journal priority.

**L3-D5: Bounded time.**

- `ts = quantize_down(clamp(wall, last_ts, ref + Δ))`, where `ref` is the median of the replicas'
  clocks [R2-A6].
- Deadlines round up with `ceil_Q`.
- The owner stamps `ts` when it appends.

**L3-D6: Pipelining and batching.**

- An input and its StepRecord usually commit together.
- There is **no speculative release of any kind**. Every output waits for commit [R3-A6].

**L3-D7: Integrity and confidentiality.**

- **Chained MAC.** Every batch carries a MAC chained under the term key, so followers cannot forge
  entries [R2-C1].
- **Per-tenant AEAD** covers payloads, seeds, KV values and tokens [R2-C2].
- **Where plaintext exists:** only in the leader's broker and in its compute processes.
- **One key hierarchy.** AEAD keys are derived per (tenant, partition, term), and the MAC chain
  rides in the AEAD's associated data [R3-C simplification].

**L3-D8: Moves and splits.**

- **A move** is a leadership transfer.
- **A split or merge** is local and runs under a barrier [R2-A2, R2-A7]:
  1. drain the outbox;
  2. resolve or carry over effects, keeping their original ids;
  3. snapshot the partition state;
  4. commit the split;
  5. children inherit the dedup tables.

  Receivers retire their watermark for the parent only when they see a "parent drained" marker.

### L3 Physics budget

| Item | Bare metal | Cloud |
|---|---|---|
| Commit (majority of 3) | ≈ 60–100 µs p50 | ≈ 0.5–3 ms |
| Leadership transfer | ≈ 1 RTT + 1 commit | same |
| Node loss | ≤ 3 s to detect + ≤ 2 s to reassign + a key fetch | same |
| Crypto, CRC and compression on the brokers | ≤ 1.2 cores per node | same |

### L3 Exported constraints

1. No cross-partition transactions; use sagas.
2. Releasers read only below the commit index.
3. Outputs and effects are named by stable id.
4. Capacity is planned at the journal × 3 and the state store × 3 × write amplification.

### L3 Falsification gates

| Gate | Pass criterion |
|---|---|
| G3.1 | Deterministic simulation + Jepsen + **TLA+ (Raft with pre-vote and check-quorum, the split barrier, DecideOnce, effects with `Attempt`/`LateResult`)**: invariants Prefix, TermStable, CommitBeforeActivation, NoResurrect, OutputCommit, DecideOnce, DedupSound, FIFO, Time, TrimSafe |
| G3.2 | Commit p50/p99 at light *and* heavy load: bare metal ≤ 100/250 µs; cloud ≤ 1.5/4 ms |
| G3.3 | Node loss: new leaders within 5 s of detection, which itself takes ≤ 3 s |
| G3.4 | A false suspicion of a leader: ≤ 1 term change, with zero lost or duplicated outputs |
| G3.5 | After a node loss, p99 on the cores that receive its partitions regresses ≤ 30% for ≤ 15 s |
| G3.6 | Compromised-node drill: forged batches are rejected, replica data is unreadable, forged Sends and forged results are rejected |

### L3 Risks

- **The key service** sits on the failover path.

---

## L4. Messaging

### L4 Contract

- **DecideOnce.** Every committed `Send` yields exactly one of: an Event at the receiver, or
  `Bounced` at the sender. Both are identified by a stable id [R2-A1].
- **Strict FIFO per (sender, receiver)**, enforced by go-back-N.
- **Bounded-effort ACK/NACK.** Quotas are kept per (source, destination) partition.
- **Timers** fire exactly once, at `ts ≥ ceil_Q(deadline)`, and only for the agent that set them.
- **Authority comes only from capabilities.** No agent can be reached by name.

### L4 Decisions

**L4-D1: Capabilities are MAC'd tokens** [R2-C-steel, R2-C5–C7].

```
token = { target, grant_id, holder lineage, rights ⊆ {send, attach}, rate, byte & wake budget,
          expiry, key_ver, MAC_{K_P(target)} }
```

- **Minting.** The target partition mints the token. It is stored encrypted in the holder's
  partition state, and guests see only sparse 64-bit handles.
- **Using it.** The receiver verifies the MAC, the holder lineage, revocation and budgets at
  admission.
- **Lifecycle.** Attenuation, `Revoke(grant_id)` with `CapRevoked`, attachments taken only through
  an explicit `adopt`, and `Bounced` strips attachments.
- **Quotas** derive from `ctx`, so exceeding one is a deterministic error.

**L4-D2: Delivery.**

- **Decide before replying.** The receiver commits an `Event` or a `Reject` before it ACKs or NACKs.
  Its dedup state is *decided-through* plus its rejections.
- **Retiring.** The sender retires a message on an ACK, or on a committed `Bounced`.
  - `OutboxAck` means "resolved through", tracked per destination partition.
  - A channel-close handshake lets the receiver drop its watermark.
- **Multicast.** One Event per destination *partition*.
- **Same-partition sends** are zero-copy.

**L4-D3: Flow control.**

- **Admission order:** grant, then agent, then tenant, then inbox. Every refusal carries the same
  bounce reason.
- **Go-back-N** per pair.
- **Credit windows on ACKs**, so senders wait instead of sending into a bounce [R3-B5].
- **Cold receivers.** Events addressed to cold agents are batched over k·Q, and waking them is
  charged to the grantee's wake budget.
  - Wakes the *platform* initiates, such as prefetch, are never charged to that budget [R3-B1].
- **Fairness.** Deficit round-robin across domains on each core.

**L4-D4: Order and timing.**

- **Canonical order** is `(ts, channel, seq)`. Guests see opaque per-channel counters.
- **Cross-domain delivery** happens at `ts_send + Δ_x`. Δ_x defaults to 2 ms and can be set per
  grant; it is defence in depth, not an isolation boundary.
- **Same-domain delivery** is immediate.

**L4-D5: Timers.**

- An agent may set timers only on itself, within a per-agent quota.
- Each timer fires at `ceil_Q(deadline)`.
- Firing is paced in gas and wake units under the tenant's bucket.

**L4-D6: Ingress.**

- **Dedup** is keyed by (principal, key), with H(payload) checked, a window, an on-disk quota and
  keyed hashing.
- **Request ids** are random 128-bit values.
- **Replies** use one-shot reply capabilities.
  - A reply is a **committed record**. Polls read it from the partition, so a gateway crash loses
    nothing [R3-C(a)].
  - Ambiguity is reported as "unknown: poll".
  - Keys minted by the gateway cannot dedup client retries; the contract says so.

**L4-D7: Identity.**

- **Ids are minted by the host** and never reused, and only created ids can materialize.
- **Creation** requires a capability with a rate and a quota.
- **Names** resolve only through **sharded, cached** directory agents. Sharding is an SDK
  requirement [R3-B4].
- **Tombstones** are kept forever, as interval sets.

### L4 Physics budget (bare metal)

| Path | Cost |
|---|---|
| Same partition | +0 bytes |
| Same node | ≈ 1 µs + one commit |
| Cross node | ≈ 0.1–0.3 ms |
| Cross domain | + Δ_x |
| Admission | MAC ≈ 0.1–0.2 µs + budget checks |

### L4 Exported constraints

- These are SDK patterns, not platform features:
  - request/response;
  - timeouts;
  - retry with go-back-N;
  - sagas;
  - sharded directories;
  - handling `adopt` and `CapRevoked`.
- Topics are agents.

### L4 Falsification gates

| Gate | Pass criterion |
|---|---|
| G4.1 | DecideOnce and FIFO hold for 100% of sends under resets, lost ACKs, failover, moves, splits and merges |
| G4.2 | A flood or bounce storm affects other agents' p99 by ≤ 5%, and wake amplification stays within budget |
| G4.3 | Cross-node p99: ≤ 0.5 ms bare metal, ≤ 5 ms cloud |
| G4.4 | 10⁶ timers in one quantum are paced, with no cross-tenant effect |
| G4.5 | The abuse suite fails to break it: name guessing, resurrection, aliasing, payload-integer deputies, revocation within one commit, NACK probing |

---

## L5. Effects & capabilities

### L5 Contract

- **What an effect is.** An effect is an output `Effect{cap_handle, params}`, with a stable id.
- **When and where it runs.** It executes only **after the requesting StepRecord is committed**,
  and only in that trust domain's **Effect Gateway**. There is no speculative path [R3-A6].
- **The result** returns as a gateway-signed Event, deduplicated by effect id. A `LateResult`
  supersedes an earlier `OutcomeUnknown` [R3-A7].
- **The class is fixed by the capability**, as two independent axes [R3-A6]:

| Delivery axis | Execution | On ambiguity |
|---|---|---|
| `read` | Repeatable by declaration and method allow-list; retried | Retry |
| `idempotent` | At least once. `Idempotency-Key = HMAC_{K_T}(cluster incarnation ‖ effect id)`, set only by the gateway [R3-A5] | Retry with the same key. When the key window expires, report `OutcomeUnknown` (never a definite failure) [R3-A4] |
| `at_most_once` | A conditional `Attempt{effect id, claimant nonce}` commits **before** sending | `OutcomeUnknown` only after the claimant gateway's lease expires. Never resent |
| `mint` | The result (a token or presigned URL) stays in the gateway; the agent receives a handle | — |

  The second axis is metering (`metered` or not), which reserves budget at the *maximum* and
  settles ambiguous calls at that maximum. Automatic retries happen only when non-processing is
  provable: a connect or TLS failure, or a 429/503 that carries retry semantics.

- **No credential ever enters** a compute process, a broker, the journal or telemetry.
- **What the system promises:** authority confinement plus information-flow control, defined in
  L5-D10. It does **not** promise to stop a hijacked agent from misusing authority it legitimately
  holds.

### L5 Decisions

**L5-D1: The gateway is stateless, and both directions are authenticated** [R3-A1].

- **Commit certificates.** The gateway executes an intent only with a **commit certificate**: the
  owner's chain tag plus one follower's ack MAC over (term, index, chain tag). The gateway also
  keeps a soft per-partition high-water mark of the term.
- **Signed results.** It **signs every result** over (effect id, H(rendered request), pinned
  versions, H(body)), and brokers verify the signature before appending.
- **Routing.** Effects are routed by rendezvous hash of their id. The owner queries that gateway
  before re-pushing, so a failover does not run in-flight LLM calls twice.
- **Durable state lives only in the partition.** Gateways hold results until a committed ack, and
  their soft state is never a commit point.

**L5-D2: Capabilities bind the origin, the schema and pinned versions.**

- **What a capability fixes:**
  - the origin;
  - method and path templates;
  - the request and response schemas and their caps;
  - the credential reference;
  - the class;
  - budgets;
  - a taint clearance and a minimum integrity.
- **Pinned versions.** Capability, policy and credential versions are **pinned into the intent at
  commit** [R3-A5].
- **Hardening checklist** [R3-A11]:
  - pinned resolution, and connect to the IP that was checked;
  - block private, metadata, IPv4-mapped, NAT64/6to4, 100.64/10, 168.63.129.16 and fd00:ec2::254;
  - no redirects unless the capability allows same-origin ones;
  - re-serialize the exact value Cedar evaluated, percent-encode path segments, and reject CR, LF and
    NUL, including in HTTP/2;
  - cap decompressed bytes, header bytes, total time and minimum transfer rate, and limit
    connections per tenant;
  - strip all auth, hop-by-hop and `Idempotency-Key` headers the agent supplies.

**L5-D3: Responses are data.** Size, content-type and header allow-lists apply, and secrets are
scrubbed as a stream across chunk boundaries, in every encoding.

**L5-D4: Policy is Cedar, evaluated in the gateway.** Its version is pinned in the intent and
recorded in the result.

**L5-D5: Budgets use escrow and are enforced by capability** [R3-A8, R3-B4].

- **Reservation.** A reservation is an attenuated, **single-use capability attached to the Effect**.
  The broker enforces single use, and the gateway verifies and settles.
- **Escrow.** Tenant budget is leased in chunks to partition-local escrow accounts (Demarcation
  protocol). Traffic drops by the chunk size, and overspend is impossible.
- **System budget agents** get a reserved admission class.
- **Reserve at issue.** Committing an Effect also debits the response cap × R plus the state bytes
  its result will need, so result appends are never refused [R3-B5].

**L5-D6: Approvals are bound to the exact request** [R3-A9].

- **The signature covers** H(rendered request), the versions, the agent, the grant, the approver,
  the expiry and a **nonce**. The broker consumes the nonce, so an approval works once.
- **The rendering** comes from a tenant-authored template, with agent text marked untrusted.
- **Approvers** come from policy, never from params.

**L5-D7: Attestation** [R3-A2].

- **When it applies:** capabilities marked `attested` (money movement, irreversible deletes).
- **What it requires** before execution, from an independent node with a time-bounded key release:
  1. Replay the invocation from its start, using the kv view as of a term **earlier** than the
     current one.
  2. Check the provenance of every input: the ingress signature, the gateway result signature, and
     the sender's commit certificate.
  3. Use a **diverse profile**: an independently rebuilt template on another arch or engine. This
     requires G1.3 to pass.
- **What it is claimed to do:** prevent *infrastructure forgery*. It does nothing against an agent
  that has been hijacked.

**L5-D8: Gateways are isolated per trust domain** [R3-A3].

- **One gateway process per active trust domain**, scaled to zero when idle, each with its own
  SPIFFE identity.
- Vault releases tenant T's secrets only to T's gateway, and only against a commit certificate.
- Workload identity or RFC 8693 token exchange is used wherever the target supports it.
- Cost: 20–40 MB per process, and 20–60 ms on the first call after idle.

**L5-D9: Streaming preview is off by default.**

- When a capability enables it, the preview is taint-checked and labelled non-committed.
- Only the final result is journaled [R3-C(a)].

**L5-D10: Information-flow control at agent granularity** [R3-A10].

- **Taint.** The broker keeps a deterministic **taint label set** per agent (64 bits): the union of
  the labels on every Event it has consumed. It travels in `ctx`, and sends carry the sender's
  taint.
- **Gateway check.** A capability declares a clearance and a minimum integrity, and the gateway
  denies the call or escalates it to approval.
- **Declassification** happens only through an approval or a declassifier capability.
- **LLM schemas** turn `tools` and URL inputs off unless they are granted.
- **SDK pattern:** CaMeL-style splitting into a privileged planner agent and quarantined reader
  agents.

### L5 Gates

| Gate | Pass criterion |
|---|---|
| G5.1 | Canary secrets never appear in compute or broker memory, the journal, the state store or telemetry |
| G5.2 | Deterministic simulation including late gateway delivery: `idempotent` runs ≥ 1 time with exactly one result; `at_most_once` runs ≤ 1 time; `LateResult` is always delivered |
| G5.3 | The confused-deputy and parser-differential suite (redirects, smuggling, SSRF families, DNS rebinding, reflected secrets, decompression bombs) is 100% blocked |
| G5.4 | Gateway overhead p99 ≤ 1 ms, excluding the target |
| G5.5 | Forged intents (no commit certificate, stale term) and forged results (bad signature) are rejected |
| G5.6 | An attested effect fed a forged input is blocked |
| G5.7 | Ambiguous metered calls settle at their reservation, never charging twice |
| G5.8 | An RCE in one domain's gateway reaches no other domain's secrets |

---

## L6. Placement, residency & admission

### L6 Contract

L6 places leaders and decides residency and admission. It **never affects correctness**, because
every move goes through L3 and every throttle only delays. It affects only latency, density and
cost.

### L6 Decisions

**L6-D1: Placement.**

- **The table** is explicit and versioned by term, and kept in FDB.
- **The balancer** is bounded-load, with trust-domain affinity, so domains per core and template RAM
  stay small (G1.9, G6.3).
- **Fault domains:** replicas sit in different racks.
- **Failover headroom:** template RAM is reserved for it.

**L6-D2: Hot agents.**

- One agent is limited to one core.
- A super-hot partition is split, or moved onto a dedicated core.
- System agents (budget escrow, directories) are sharded by design.

**L6-D3: Instance residency** (default profile).

- Between invocations there is **nothing resident**.
- **During an invocation's awaits:**
  - Keep the instance warm while (expected wait × RAM cost) < (replay CPU × CPU cost).
  - Otherwise **drop it, which writes nothing**.
  - When the result arrives, replay or reuse.
- **Prefetching** (re-materializing ahead of time) starts at the predicted completion time minus
  2× the wake time, and only into free RAM.
- *Image profile:* eviction has to pay back its checkpoint writes [R3-B1].
  - Score = bytes × E[idle] ÷ (wake + dirty × R × WA × NAND price), and only above break-even.
  - Clean agents go first.
  - An agent that is waiting on an effect is never moved to the overflow tier.

**L6-D4: Tiers.**

| Tier | What it holds |
|---|---|
| RAM | Running invocations |
| Local NVMe | The Raft state machine, image checkpoints and the retention archive |
| Overflow object storage | Only when the store is > 75% full *and* the agent has been idle > 14 days. Packed per-partition objects of at least 64 MiB, plus an asynchronous DR stream [R3-B-steel] |

**L6-D5: Admission.**

- **Per-tenant budgets:**
  - broker-measured CPU-ns;
  - gas/s;
  - journal B/s;
  - RAM;
  - state bytes;
  - wake I/O.
- **Enforcement** is local leases plus deficit round-robin across domains on each core.
- **Under overload:**
  - shed new ingress first;
  - per-session credits keep at least 10% of capacity for new sessions, so work in progress cannot
    starve them;
  - result appends were reserved when the effect was issued, so they are never refused [R3-B5].

**L6-D6: Rebalancing** is rate-limited, with hysteresis.

### L6 Gates

| Gate | Pass criterion |
|---|---|
| G6.1 | Residency regret ≤ 5%: instances dropped and then needed before break-even. For the image profile, eviction regret ≤ 5% |
| G6.2 | ≥ 80% RAM utilization without eviction storms |
| G6.3 | Domains per node and template RAM stay within G1.9 at the reference mix, counted by **domains**, sandbox agents included |
| G6.4 | Rebalancing regresses p99 by ≤ 5% |
| G6.5 | Under 2× overload, new-session admission stays ≥ 10%, and no result append is refused |

---

## L7. Observability & audit

### L7 Contract

- Any committed step **within its retention class** can be reproduced bit-exactly, with
  authorization.
- Telemetry costs ≤ 1% CPU.
- Payloads never leave the journal without the tenant's authorization.

### L7 Decisions

**L7-D1: Replay within retention.**

- **Debugging** runs on a fork, under a **replay-equivalence profile**: the same `.cwasm` and gas
  table, plus read-only debug hooks. Divergence in a debug run is not fatal.
- **Old profiles** replay inside **microVM isolation**, because old engines carry known escapes
  [R3-B7].

**L7-D2: Flight recorder.**

- **Records:**
  - one-second sketches per (core, domain);
  - exception records;
  - sampled per-step records.
- **Mechanics:**
  - fixed binary format, zero allocation;
  - flushed every 100 ms to a ring on the PLP NVMe, plus pstore;
  - correlated by causal id.
- **Trust.** Only facts the broker measures are used for enforcement and billing [R3-B9].

**L7-D3: Auditor.**

- **Inputs are signed.** The ingress and gateway MAC their inputs, and admission and audit both
  verify them.
- **Who audits.** A follower audits the partitions it replicates, under a time-bounded key release.
- **What it does:**
  - samples invocations and replays them;
  - runs 0.1% as **N-version replays** on wasmtime's Pulley interpreter, to catch miscompiles;
  - stratifies sampling by core, to catch silent data corruption;
  - triages divergence as in L2-D3.

**L7-D4: Incidents are pointers.** An incident is recorded as (agent, invocation, step, profile)
plus a window of the flight recorder. There are no memory dumps.

**L7-D5: Access.**

- **Authorization.** Replay and payload access require the tenant's authorization and a key
  release.
- **Audit log.** Operator access is written to an append-only log kept outside tenant partitions.
- **Signals exported:**
  - NAND wear (DWPD) per node and per tenant;
  - domains per node;
  - admission delay, split by cause;
  - wake p99 per tier;
  - RDT cache and bandwidth occupancy [R3-B10].

### L7 Gates

| Gate | Pass criterion |
|---|---|
| G7.1 | Telemetry costs ≤ 1% CPU |
| G7.2 | Any step within retention reproduces bit-exactly offline |
| G7.3 | The auditor covers ≥ 1% of invocations per day, 100% of attested effects, and N-version replay on 0.1% |

---

## Appendix A: Risk register and gate order

The ranking blends probability and impact. It started from the whole-system red team [R3-C] and
was updated for v3.0.

| # | Risk | Exposed soonest by |
|---|---|---|
| 1 | CPython-wasm instrumentation and per-invocation start costs make E-actors CPU-expensive | G1.5, G1.4, G2.2 |
| 2 | Real agent loops chain many awaits per invocation, so O(n²) replay | G2.5, plus traces of real agents |
| 3 | The density claim fails on NAND or RAM | G2.7 |
| 4 | The Raft, split and effect protocols contain an interleaving bug | G3.1 (TLA+ first) |
| 5 | Cross-profile determinism fails, which breaks attestation diversity and N-version audit | G1.3 |
| 6 | An `OutcomeUnknown`/`LateResult` race at the gateway | G5.2 |
| 7 | Gateway parser RCE | G5.3, G5.8 |
| 8 | The cost of trust domains (template RAM, sandbox agents) | G1.9, G6.3 |
| 9 | Image-profile machinery: card misses or seal-sequence gaps | G1.2, plus the whole-image hash |
| 10 | The key service as an availability bottleneck | G3.3 |

**Run these five gates first.** Each is the cheapest information per dollar.

1. **G1.5 + G1.4.** Instrument CPython-wasm and run pyperformance and a reference agent invocation.
   This takes days, and it decides whether E-actors are affordable for Python.
2. **G2.5 + G2.7.** Run a capacity model fed by traces of real LLM agents (await counts, state
   sizes, bytes). This is spreadsheet-cheap, and it decides the density claim.
3. **G3.1, the TLA+ part.** Raft with pre-vote and check-quorum, the split barrier, DecideOnce and the effect
   lifecycle (`Attempt`, `LateResult`, `UpgradeForced`).
4. **G1.3.** Differential fuzzing across engine builds, architectures and Pulley. This costs
   CPU-hours with existing fuzzers.
5. **G5.3.** Run the confused-deputy and parser suite against a gateway prototype.

---

## Appendix B: What we promise, and what we don't

| We promise | We do not promise |
|---|---|
| Exactly-once agent state transitions (an invocation's KV writes apply atomically at `Done`) | Atomicity across agents. Use sagas |
| DecideOnce, FIFO, exactly-once in effect for agent messages | Global or causal order across senders |
| No output released before it commits, and nothing released by a deposed owner that wasn't already committed | That a committed output is released exactly once. It is released at least once and deduplicated by id |
| External effects get exactly their class semantics, and ambiguity is reported as `OutcomeUnknown` | Exactly-once execution at third parties that don't honour idempotency keys or fencing |
| Consistency safety independent of clocks | Time-based policies independent of clocks (key windows, expiry, retention) |
| A compromised node is limited to the partitions it owns, audits or attests, and replica copies are unreadable and unforgeable | Byzantine fault tolerance for the partitions a compromised node owns |
| Authority confinement and information-flow control per agent | Stopping a hijacked agent from misusing authority it legitimately holds |
| No in-guest timer finer than Q, and process isolation between trust domains | Freedom from every microarchitectural side channel within one trust domain |

---

## Appendix C: Deleted from v2 (simplifications that kept every guarantee)

| Deleted | Why |
|---|---|
| Heap persistence as the default | Reversal #8 (L2-D0). It survives as the image profile |
| Output elision | Replaced by delta-encoding prompts [R3-C8] |
| Speculative `read` | It contradicted tenet 2 [R3-A6] |
| Hot standby | Attestation materializes from the state machine instead |
| MPK shared tier | A weaker, second isolation model |
| Per-core replay-debt cap | Its cost grew as N² [R2-B1] |
| Hand-rolled sealable loglets | Replaced by Raft [R2-A-steel] |
| Two separate key hierarchies | Merged into one derivation [R3-C] |
| LSNs in fencing tokens | The token is now an opaque lineage counter, optional per capability [R3-A12] |
