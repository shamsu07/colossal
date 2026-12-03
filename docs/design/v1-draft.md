# v1 Draft (Gemini) — preserved verbatim for reference

> This is the original draft that v2 (`architecture.md`) revises. Kept unchanged so every
> critique in `v1-critique.md` can be checked against the source text.

# Architecture Specification: The Hyper-Dense WebAssembly Agent Runtime

## I. Core Philosophy and Intention

The standard industry approach to scaling AI agents relies on wrapping legacy dynamic language runtimes (Python, Node.js) inside OS-level virtual machines or OCI containers (Docker, Firecracker). This top-down approach optimizes for developer convenience at the expense of system physics, resulting in hundreds of milliseconds of cold-start latency, massive memory bloat, and network I/O thrashing during state snapshots.

Our intention is a pure, **bottom-up infrastructure design**. We are engineering a hyper-optimized, distributed engine capable of executing millions of autonomous, stateful agents concurrently on a minimal hardware footprint.

**Core Tenets:**

1. **Physics Over Legacy:** We reject OCI containers and the Linux kernel boot process. We use WebAssembly (Wasm) to achieve microsecond instantiation and absolute memory safety.
2. **Strict Consistency (CP over AP):** Because agents execute real-world side effects (financial transactions, API mutations), network partitions cannot result in split-brain execution.
3. **Zero-Trust by Default:** Agents are treated as mutually hostile, untrusted payloads. They have no network access and hold no ambient credentials.
4. **Deterministic Execution:** Routing, scheduling, and observability must be entirely lock-free and deterministic to prevent cascading failures at scale.

Our strategic direction dictates that we freeze this infrastructure layer first. Once the engine's physics are mathematically sound, we will construct custom SDKs (for Rust, TypeScript, and Python) that compile down to this specific Wasm architecture, forcing the application layer to conform to our optimized physics.

---

## II. Layer 1: The Execution Engine (Compute)

We abandon the OS-level virtualization bottleneck in favor of a `Rust` and `WebAssembly` foundation.

* **The Host Environment:** A Rust-based host utilizing the `tokio` asynchronous runtime.
* **The Execution Sandbox:** `wasmtime` (Bytecode Alliance). Agents compile to `.wasm` binaries.
* **Performance Profile:** Module instantiation requires ~50 microseconds. A single standard node can multiplex tens of thousands of concurrent agents.
* **Asynchronous I/O Delegation:** Agents do not execute blocking network calls. When an agent requires external I/O, it yields execution via the WebAssembly System Interface (WASI). The Rust host suspends the Wasm state, executes the async HTTP request via `tokio`, and immediately returns the OS thread to the worker pool. When the I/O completes, the Rust host injects the response and resumes the Wasm module.

## III. Layer 2: State and Memory Management

Pushing full memory snapshots (e.g., 10MB) over the network at 100,000 requests per second destroys network bandwidth. We solve this using differential state tracking.

* **Linear Memory Mapping:** Wasm utilizes a flat, contiguous byte array for memory.
* **Dirty Page Tracking:** Using OS-level page faults (`mprotect` or Hardware Memory Protection Keys), the `wasmtime` engine tracks the specific 4KB chunks of memory the agent modifies during its execution slice.
* **Microscopic Deltas (Write Path):** When an agent yields for an API call, the runtime extracts only the "dirty pages." This results in microscopic patches (e.g., 16KB) rather than full snapshots.
* **Instant Resumption (Read Path):** The worker node pulls the base memory map, applies the tiny dirty page patches, and resumes execution in microseconds.
* **Background Compaction:** A background Rust service continuously squashes accumulated delta patches into a new Base Snapshot to maintain O(1) read latency.

## IV. Layer 3: Communication and Routing

Direct RPC (Point-to-Point) HTTP calls between agents create blocking cascades. Global Pub/Sub creates filtering bottlenecks. We implement deterministic **Virtual Actor Mailboxes**.

* **Location Transparency:** Every agent operates under a unique deterministic ID.
* **Partitioned Log Mailboxes:** We utilize a high-throughput, partitioned append-only log (e.g., Redpanda). The Agent ID is hashed to assign it to a specific partition.
* **Asynchronous Message Passing:** Agents communicate by instructing the Rust host to drop a payload into the target agent's partition. The sending agent immediately yields.
* **Worker Consumption:** Rust worker nodes consume from specific log partitions. Upon detecting a message, the worker loads the target agent's Wasm state, injects the payload, and executes the wake-up. No agent ever hangs waiting for another.

## V. Layer 4: The Distributed Storage Engine

To guarantee 100% Strict Consistency (Exactly-Once Execution) without sacrificing the blob throughput required for memory deltas, we split the control plane from the data plane.

| Component | Technology | Purpose & Mechanism |
| --- | --- | --- |
| **Control Plane (Metadata)** | **FoundationDB** | ACID-compliant, strictly serializable distributed KV store. Tracks epoch numbers and file paths for memory deltas. Prevents split-brain execution by rejecting conflicting wake-up transactions across the cluster. |
| **Hot Data Plane (Blobs)** | **Local NVMe / Ceph** | The Rust worker writes the binary delta patch directly to high-speed storage. It then commits a micro-transaction to FDB linking the Agent ID to this file path. |
| **Cold Data Plane** | **S3 / MinIO** | An asynchronous process drains compacted base memory snapshots from the NVMe drives into cheap, durable object storage for long-term hibernation. |

## VI. Layer 5: Zero-Trust Security (Egress)

Agents execute LLM-generated logic and are highly susceptible to prompt injection. The runtime enforces an absolute security perimeter at the WASI boundary.

* **Zero Ambient Secrets:** API keys (OpenAI, Stripe, internal databases) are mathematically excluded from the Wasm linear memory.
* **The WASI Capability Proxy:** When an agent attempts `wasi_http_fetch()`, the Rust host intercepts the call. The Wasm module itself has zero raw socket access.
* **Just-In-Time Credential Injection:** The Rust host evaluates an internal policy engine (e.g., Open Policy Agent). If authorized, the host fetches the required secret from a secure Vault, injects the `Authorization` headers into the outbound HTTP request, fires it, and returns only the sanitized response body to the agent.

## VII. Layer 6: Scheduling and Memory Tiering

To prevent storage I/O from bottlenecking the sub-millisecond execution goal, compute must migrate to where memory is hot.

* **Partition-to-Worker Affinity:** Using Consistent Hashing, Redpanda partitions are mapped exclusively to specific Rust worker nodes. An agent assigned to Partition 42 will always execute on Worker Node #7. Subsequent rapid-fire messages hit the agent while its Wasm memory is still sitting in the node's L1 cache.
* **3-Tier Memory Hierarchy:**
1. **Hot RAM:** Active Wasm modules instantiated in `wasmtime`. (Microsecond latency).
2. **Warm NVMe:** Suspended agents. Instance is torn down, but delta patches remain on local PCIe Gen5 NVMe. (100–500 microsecond wake-up).
3. **Cold S3:** Hibernating agents. (50–100 millisecond wake-up).

* **LRU Eviction Engine:** A background thread monitors RAM utilization. Approaching 85% capacity, it asynchronously generates final dirty-page deltas for the Least Recently Used agents, flushes them to NVMe, commits the metadata to FoundationDB, and drops the instances from RAM.

## VIII. Layer 7: Observability

Statistical sampling is unacceptable for state-mutating AI agents; 100% trace fidelity is required. We achieve this via a "Flight Data Recorder" model that avoids JSON serialization and network blocking on the hot path.

* **Lock-Free Ring Buffers:** Every Rust `tokio` thread possesses a pre-allocated chunk of RAM acting as a lock-free ring buffer. System calls, memory delta sizes, and WASI egress targets are pushed as packed binary structs.
* **Zero-Allocation:** The hot path requires zero heap allocations and zero network I/O.
* **Async Harvesting:** A dedicated background thread sweeps these buffers, compresses the binary traces (via LZ4/Zstd), and streams them to an external columnar database (e.g., ClickHouse).
* **Crash Dump Trigger:** Upon fatal Wasm traps or egress policy violations, the Rust host instantly freezes the agent, dumping the entire ring buffer contents to NVMe as a complete, microsecond-accurate incident report.
