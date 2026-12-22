# Measurements

What the current build does, how to measure it again, and what the numbers can't tell you. Older
results are in this file's git history.

All of it was measured in December 2026. The [cloud numbers](#three-machines-on-aws) come from four
AWS machines, and the rest from one Apple M5 Pro with 15 cores and 24 GiB, running macOS 27,
Rust 1.98.1, Go 1.26.5 and wasmtime 51. **The Mac's numbers are no evidence for a design gate that
names bare metal or cloud hardware.**

## Commit latency

G3.2 asks for commits within 1.5 ms at p50 and 4 ms at p99 in the cloud, and within 100 µs and
250 µs on bare metal, at light and at heavy load.

The load test starts three `colossal node` processes that hold 1,000 agents. Each client sends one
event at a time and waits until it commits. An agent handles its event in one step, which counts
it and checks its sequence number. After each batch a quorum read checks every agent's count,
last value and sequence.

### Three machines on AWS

Commit `be8dabd` on 22 December 2026, with the [trial procedure](linux-checks.md). Three nodes and a
separate client, each an `m7i-flex.large` (2 vCPUs, 8 GiB) on hardware of its own in `ap-south-1a`,
with a 40 GB gp3 volume at its default 3,000 writes a second. Ubuntu 24.04, kernel 7.0.0-1021-aws,
ext4, mutual TLS. A ping between them takes 0.23–0.39 ms. Each cell gives three trials of five
seconds.

| Partitions | Clients | p50 | p99 | Commits/s |
|---:|---:|---:|---:|---:|
| 1 | 1 | 1.33–1.41 ms | 2.43–2.47 ms | 684–715 |
| 1 | 4 | 1.25–1.29 ms | 1.88–1.98 ms | 2,940–3,070 |
| 1 | 16 | 1.47–1.56 ms | 2.84–2.90 ms | 9,970–10,480 |
| 1 | 64 | 1.75–1.80 ms | 3.52–4.12 ms | 33,700–34,400 |
| 8 | 1 | 1.36–1.39 ms | 2.47–2.57 ms | 685–708 |
| 8 | 4 | 1.48–1.49 ms | 2.03–2.07 ms | 2,670–2,690 |
| 8 | 16 | 1.73–1.75 ms | 2.87–2.94 ms | 8,740–8,800 |
| 8 | 64 | 2.14–2.16 ms | 5.11–5.35 ms | 27,300–27,700 |

G3.2's cloud bound holds in every trial with one and four clients. With 16, p99 is inside it and p50
is at the line on one partition and over it on eight. With 64, p50 misses it everywhere, and p99 in
one trial of three on one partition and in all three on eight. The nodes' CPUs are nearly full by
then: in the longer run below, the busiest one used 80% of its two vCPUs.

The disk is most of what is left with one client. A durable 4 KiB write to gp3 takes 0.9 ms at the
median and 1.3 ms at p99, because the volume is on the network. The [design](design/architecture.md)
assumes local drives with power-loss protection, which take microseconds.

Overlapping batches only helps if they don't share a block in Linux's page cache. This kernel keeps
the file's zeros in large folios, and a batch waits until the others in its folio are written. So the
zeros leave the cache once they are on disk. Three writers on neighbouring pages, started 350 µs
apart:

| Zeros | p50 | p99 | Writes/s |
|---|---:|---:|---:|
| In the page cache | 2.67 ms | 3.63 ms | 1,307 |
| Dropped from it | 0.87 ms | 1.18 ms | 2,427 |

The first build we ran there (`041e278`) took 3.3 ms at p50 with one client and 6.1–6.4 ms with 64,
at 9,200–10,100 commits a second. Its syncs also waited for ext4 to record new blocks, 2.9 ms each.

For a longer run, two tenants shared eight partitions and 64 clients sent for a minute, ten times
over. Every round committed 25,900–27,400 inputs a second, with p50 at 2.14–2.19 ms and p99 at
5.4–7.4 ms, and nothing was refused. Agents handle about 18,000 a second on these machines, so each
round then took 28–30 s to catch up, and every count was right. On the two nodes we sampled, resident
memory passed 600 MiB in the first two minutes and then stayed between 610 and 705 MiB. A node's
files grew to 3.3 GiB, since the archive keeps all history.

### One drive per node

Three nodes on one Mac would share its SSD, which flushes one write at a time. Here each node has a
RAM volume of its own, where a flush takes 86 µs at the median and 110 µs at p99 (140 µs and
225 µs with all three busy). This leaves out the network. Each cell gives two batches of four
seconds.

| Partitions | Clients | p50 | p99 | Commits/s |
|---:|---:|---:|---:|---:|
| 1 | 1 | 251–253 µs | 441–569 µs | 3,750–3,810 |
| 1 | 4 | 428–436 µs | 770–786 µs | 8,900–9,000 |
| 1 | 16 | 559–575 µs | 1.01–1.13 ms | 26,600–27,200 |
| 1 | 64 | 1.24–1.25 ms | 2.01–2.16 ms | 50,300–51,200 |
| 8 | 1 | 260–264 µs | 521–540 µs | 3,600 |
| 8 | 4 | 522–530 µs | 0.92–1.11 ms | 7,000–7,300 |
| 8 | 16 | 747–767 µs | 1.25–1.51 ms | 18,700–20,700 |
| 8 | 64 | 1.31–1.33 ms | 3.04–3.12 ms | 43,800–44,600 |

Letting batches overlap, which helps on AWS, cost a little here. In runs side by side, the build
before it (`25d6a98`) took 251–252 µs at p50 and 360–380 µs at p99 with one client, and this one
259–263 µs and 532–540 µs. Batches now fill whole pages, so the journal moves to a new file more
often, and each one opens the file again, which takes about 10 µs on macOS.

### The kernel's own share

To see what is left when the drive is fast, we replaced the journal's sync with a plain `fsync` in
a scratch build. On these volumes that takes 14 µs at the median and 26 µs at p99, which is
in the range the [design study](design/stress-tests.md) gives for drives that keep their cache
through a power cut.

| Partitions | Clients | p50 | p99 | Commits/s |
|---:|---:|---:|---:|---:|
| 1 | 1 | 124 µs | 304–308 µs | 7,500–7,700 |
| 1 | 4 | 204 µs | 447–453 µs | 18,300–18,400 |
| 1 | 16 | 329–336 µs | 707–709 µs | 43,800–44,900 |
| 1 | 64 | 0.90–0.92 ms | 1.79–1.84 ms | 64,700–66,300 |
| 8 | 1 | 128 µs | 310–325 µs | 7,200–7,300 |
| 8 | 64 | 0.96–0.97 ms | 2.57–2.65 ms | 56,800–57,800 |

Every row is outside the bare-metal bound: with one client by 24–28 µs at p50 and 54–75 µs at p99.
A client sends again as soon as it is answered, so with 64 of them the median is about 64 divided by
the rate: 100 µs would take some 640,000 commits a second. One event loop per node is far from that,
and G3.2 doesn't say what rate counts as heavy.

### One shared SSD

macOS flushes the drive's own cache on every sync, which takes about 3 ms on this SSD, and three
nodes wait for each other. The drive decides these numbers.

| Clients | p50 | p99 | Commits/s |
|---:|---:|---:|---:|
| 1 | 7.0 ms | 11.9–13.0 ms | 140–144 |
| 64 | 20.0–20.1 ms | 33–39 ms | 2,900–3,100 |

Batches that overlap get in each other's way on a drive that flushes one at a time: with 64 clients
it did 3,400–3,500 commits a second before.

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
- **Overlapping syncs on a fast drive.** Batches got smaller: on RAM volumes p50 rose from about
  415 to 473 µs with 4 clients and from 1.15 to 1.34 ms with 64. So syncs start at least 333 µs
  apart, and a drive that takes less than that does one at a time.
- **Four syncs at once, 250 µs apart.** Within a few percent of three in five-second runs on AWS. In
  one 30-second run each with 64 clients, it did 25,600 commits a second and three did 28,800. It
  can ask gp3 for 4,000 writes a second, and the volume allows 3,000.
- **Overlapping batches through the page cache as it is.** Each sync on AWS took 1.5–2.0 ms instead of
  0.9 ms, and p50 with 16 clients rose from 2.06 to 3.49 ms.
- **Direct writes (`O_DIRECT`) for the journal.** As fast as dropping the zeros from the page cache,
  but then the frames aren't cached either. Moving to the next file reads the live ones back, and on
  gp3 with eight partitions that held up commits for 0.66–1.42 s. From the cache it takes 43–89 ms.
- **A 4 MiB compaction floor, floors that differ by partition, and link-time optimisation** all
  stayed within the noise.

## Large state

The [test](../tests/runtime/load.rs) stores 1 MiB per agent while one node is down, compacts, stops
the healthy follower, and times how long the returning node takes to receive the state and take
part in a new commit. It then kills every process and checks each byte through the recovered node.
One run each, on the shared SSD:

| State | Catch up and commit | Restart and check |
|---:|---:|---:|
| 64 MiB | 0.63 s | 1.57 s |
| 272 MiB | 1.33 s | 1.71 s |
| 1,024 MiB | 2.55 s | 2.20 s |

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
system and its disk cache running, so for power cuts we followed [loss of a
machine](linux-checks.md#loss-of-a-machine) on the [AWS machines](#three-machines-on-aws), with eight
partitions and 64 clients. Each time we cut off the node that led the most partitions, with an EC2
stop that skips the operating system's shutdown.

| Power cut | Led | Inputs acknowledged | Lost |
|---|---:|---:|---:|
| After a 20 s load | 5 of 8 | 536,372 | 0 |
| 30 s into a 120 s load | 6 of 8 | 2,612,336 | 0 |

In the second, the other two nodes led all eight partitions within 2.4 s of the last ping that the
machine answered, and the load went on. Both times every agent's count, last value and sequence was
right with the machine off, with it back, and with another node killed, so that the recovered one had
to vote. The system logs show no shutdown before either cut. An EC2 stop doesn't test a drive that
loses its own write cache, since the volume keeps what it has accepted.

## Three-machine procedure

Use the [Linux preflight and trial procedure](linux-checks.md) with three named machines and separate
drives. It uses mutual TLS, records the host and build, and checks acknowledged inputs after a
machine goes down. Publish the hardware, where the clients ran, and every trial, including the ones
that failed. We ran it [on AWS](#three-machines-on-aws), and nobody has run it on bare metal.
