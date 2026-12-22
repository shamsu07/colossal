# Measurements

What the current build does, how to measure it again, and what the numbers can't tell you. Older
results are in this file's git history.

Everything here was measured in December 2026 on one Apple M5 Pro with 15 cores and 24 GiB, running
macOS 27, Rust 1.98.1, Go 1.26.5 and wasmtime 51. **None of it is evidence for a design gate that
names bare metal or cloud hardware.** That takes the [three-machine procedure](#three-machine-procedure).

## Commit latency

G3.2 asks for commits within 1.5 ms at p50 and 4 ms at p99 in the cloud, and within 100 µs and
250 µs on bare metal, at light and at heavy load.

The load test starts three `colossal node` processes that hold 1,000 agents. Each client sends one
event at a time and waits until it commits. An agent handles its event in one step, which counts
it and checks its sequence number. After each batch a quorum read checks every agent's count,
last value and sequence.

### One drive per node

Three nodes on one Mac would share its SSD, which flushes one write at a time. Here each node has a
RAM volume of its own, where a flush takes 86 µs at the median and 110 µs at p99 (140 µs and
225 µs with all three busy). This leaves out the network. Each
cell gives two batches of four seconds. "Before" is `4c33ce6`, measured with the same harness.

| Partitions | Clients | p50 before | p50 | p99 before | p99 | Commits/s before | Commits/s |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 1 | 261 µs | 235–239 µs | 409–412 µs | 336–341 µs | 3,700 | 4,100 |
| 1 | 4 | 436–441 µs | 414–423 µs | 652–667 µs | 608–637 µs | 9,000 | 9,200–9,500 |
| 1 | 16 | 623–624 µs | 548–564 µs | 889–919 µs | 768–796 µs | 24,500–25,100 | 27,700 |
| 1 | 64 | 1.28–1.30 ms | 1.13–1.18 ms | 1.85–2.14 ms | 1.65–1.67 ms | 46,600 | 53,100–53,700 |
| 8 | 1 | 261–265 µs | 241–243 µs | 381–401 µs | 358–367 µs | 3,700 | 4,000 |
| 8 | 4 | 559–560 µs | 508–511 µs | 836–842 µs | 754–773 µs | 7,000 | 7,500–7,700 |
| 8 | 16 | 860–877 µs | 702–709 µs | 1.34–1.36 ms | 1.03–1.06 ms | 16,600–17,900 | 20,700–22,300 |
| 8 | 64 | 1.65–1.68 ms | 1.28–1.32 ms | 4.29–6.08 ms | 3.00–3.06 ms | 35,300 | 43,100–45,200 |

Every row is inside the cloud bound, before any network delay.

### The kernel's own share

To see what is left when the drive is fast, we replaced the journal's sync with a plain `fsync` in
a scratch build. On these volumes that takes 14 µs at the median and 26 µs at p99, which is
in the range the [design study](design/stress-tests.md) gives for drives that keep their cache
through a power cut.

| Partitions | Clients | p50 | p99 | Commits/s |
|---:|---:|---:|---:|---:|
| 1 | 1 | 113 µs | 224–225 µs | 8,400–8,500 |
| 1 | 4 | 186–195 µs | 303–364 µs | 19,600–20,600 |
| 1 | 16 | 322–350 µs | 586–631 µs | 44,100–47,900 |
| 1 | 64 | 0.89–1.30 ms | 1.37–7.24 ms | 41,100–70,000 |
| 8 | 1 | 116–118 µs | 215–229 µs | 8,100–8,400 |
| 8 | 64 | 0.89–0.91 ms | 2.29–2.58 ms | 61,400–62,900 |

With one client the p99 is inside the bare-metal bound and the p50 is 13–18 µs outside it. With
more clients both are outside. A client sends again as soon as it is answered, so with 64 of them
the median is about 64 divided by the rate: 100 µs would take some 640,000 commits a second. One
event loop per node is far from that, and G3.2 doesn't say what rate counts as heavy.

### One shared SSD

macOS flushes the drive's own cache on every sync, which takes about 3 ms on this SSD, and three
nodes wait for each other. The drive decides these numbers.

| Clients | p50 | p99 | Commits/s |
|---:|---:|---:|---:|
| 1 | 7.0 ms | 10.1–10.3 ms | 141–145 |
| 64 | 18.0 ms | 39–43 ms | 3,400–3,500 |

One client did 122 commits a second before, at a p50 of 8.9 ms. The rate with 64 clients has not
changed.

### Run it

```sh
cargo test --release --test runtime load::load -- --ignored --exact --nocapture
```

This runs 1, 4, 16 and 64 clients on one partition and then on eight. It prints acknowledgement
latency first, then the rate through the last check, which includes any steps still running when
the clients stopped. Set these to change it:

| Variable | Meaning |
|---|---|
| `COLOSSAL_LOAD_CLIENTS` | This many clients only. |
| `COLOSSAL_LOAD_DEPTH` | `0` for one partition, `3` for eight. |
| `COLOSSAL_LOAD_SECONDS`, `COLOSSAL_LOAD_ROUNDS` | How long a batch lasts, and how many run on each cluster. |
| `COLOSSAL_LOAD_DIRS` | Three directories separated by commas, one for each node's data. |

To make a 2 GiB RAM volume on macOS (it is gone when ejected):

```sh
diskutil erasevolume APFS colossal-1 $(hdiutil attach -nomount ram://4194304)
```

For where the time goes inside a node, see [journal timing](linux-checks.md#memory-under-load).

### Tried and not kept

- **Holding back steps that nobody waits for**, so that they share the next input's sync. One client
  on one partition got faster (p50 221 µs, p99 282–305 µs). On eight partitions its p99 rose from
  358–367 µs to 475–727 µs, and a read just after a send would nearly always miss the step.
- **Proposing while the leader's own sync is in flight.** Batches got smaller: p50 rose from about
  415 to 473 µs with 4 clients and from 1.15 to 1.34 ms with 64.
- **A 4 MiB compaction floor, floors that differ by partition, and link-time optimisation** all
  stayed within the noise.

## Large state

The [test](../tests/runtime/load.rs) stores 1 MiB per agent while one node is down, compacts, stops
the healthy follower, and times how long the returning node takes to receive the state and take
part in a new commit. It then kills every process and checks each byte through the recovered node.
One run each, on the shared SSD:

| State | Catch up and commit | Restart and check |
|---:|---:|---:|
| 64 MiB | 0.30 s | 1.57 s |
| 272 MiB | 1.21 s | 1.71 s |
| 1,024 MiB | 2.41 s | 2.23 s |

A snapshot is streamed from the store in blocks. When that was added, sampled resident memory during
a 1,024 MiB transfer peaked at 55 MiB on the leader and 17 MiB on the follower, without the worker
processes. It has not been measured again since.

```sh
COLOSSAL_SNAPSHOT_MIB=1024 cargo test --release --test runtime \
  load::large_state_snapshot -- --ignored --exact --nocapture
```

## Cost of a step

The same counter in [Rust](../agents/counter) and [Go](../agents/counter-go): it reads its count,
makes one external call and writes the sum. Each timing covers 1,000 runs, and the ranges three runs
of the whole measurement. Workers ran under macOS's sandbox, without the pooling allocator or the
copy-on-write snapshots that the design counts on.

| | Rust | Go |
|---|---|---|
| Wasm size | 27 KiB | 1,855 KiB |
| Compile, once per template and worker | 16–18 ms | 629–637 ms |
| Fresh instance, p50 / p99 | 4.5–4.6 / 7.0–11.1 µs | 92–93 / 120–123 µs |
| First step, p50 / p99 | 2.3 / 4.6–5.8 µs | 1.6–1.7 / 3.8–4.0 µs |
| Second step on a warm instance, p50 / p99 | 0.46 / 0.58–0.63 µs | 0.58 / 0.75 µs |
| Rebuild by replay, p50 / p99 | 8.0–8.4 / 13–16 µs | 96–97 / 125–129 µs |
| Linear memory of a waiting instance | 1,152 KiB | 2,368 KiB |
| Resident memory of a waiting instance | 70 KiB | 1,497 KiB |
| One invocation, end to end | 72–78 µs | 261–271 µs |

- **Rebuild by replay** is a fresh instance plus the first step. A worker does this before each step
  that resumes an invocation, since workers keep no instances yet.
- **End to end** is two steps, each a round trip to the worker process, two journal syncs shared by
  1,000 agents, and the store reads and writes.
- An idle agent takes 398 bytes of memory, measured over 100,000 agents. Its state is on disk.
- One invocation takes 408 bytes of journal, in two entries.

| Gate | Design | Rust | Go |
|---|---|---|---|
| G1.1 fresh instance, p99 | ≤ 10 µs | 7–11 µs, at the line | 12 times over |
| G1.6 overhead per resident agent | ≤ 150 KiB | 70 KiB | 10 times over |
| G2.2 invocation start, p99, with 64 KiB of state | ≤ 1 ms | 13–16 µs with a few bytes of state | 125–129 µs with a few bytes of state |

Go's extra cost is start-up: instantiating a 1.9 MB module and starting its runtime, for every fresh
instance. The design's answer is to start from a snapshot taken after start-up.

To run it (it needs Go 1.24 or later):

```sh
cargo test --release cost -- --ignored --nocapture
```

## Faults and recovery

| Check | How to run it |
|---|---|
| A simulated network loses, repeats and delays messages while nodes crash. Safety is checked after every tick, and progress once the faults stop. | `COLOSSAL_SEEDS=300 cargo test --release simulation` |
| Every process is killed during load over mutual TLS and restarted. Counts must match a file that the clients kept outside the cluster. | `cargo test --release --test runtime load::authenticated_restart -- --ignored --exact` |
| The same without TLS and with two tenants, killed right after the last acknowledgement. | `COLOSSAL_LOAD_TENANTS=2 COLOSSAL_LOAD_RESTART=1` with the load command above |
| Backup and restore of three stopped nodes, and rejection of swapped stores. | `cargo test` |

All of them pass on this build, the simulation with 300 seeds. Killing a process leaves the operating
system and its disk cache running, so none of this shows what a power cut does.

## Three-machine procedure

Use the [Linux preflight and trial procedure](linux-checks.md) with three named machines and separate
drives. It uses mutual TLS, records the host and build, and checks acknowledged inputs after a
machine goes down. Publish the hardware, where the clients ran, and every trial, including the ones
that failed. Nobody has run it yet.
