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

Commit `3fd5b87` on 22 December 2026, with the [trial procedure](linux-checks.md). Three nodes and a
separate client, each an `m7i-flex.large` (2 vCPUs, 8 GiB) on hardware of its own in `ap-south-1a`,
with a 40 GB gp3 volume at its default 3,000 writes a second. Ubuntu 24.04, kernel 7.0.0-1021-aws,
ext4 with `lazytime`, mutual TLS. A ping between them takes 0.23–0.39 ms. Each cell gives three
trials of five seconds.

| Partitions | Clients | p50 | p99 | Commits/s |
|---:|---:|---:|---:|---:|
| 1 | 1 | 1.35–1.36 ms | 1.88–1.97 ms | 722–728 |
| 1 | 4 | 1.34–1.35 ms | 1.88–1.96 ms | 2,880–2,910 |
| 1 | 16 | 1.49–1.50 ms | 2.21–2.27 ms | 10,430–10,440 |
| 1 | 64 | 1.67–1.72 ms | 4.20–4.51 ms | 35,200–36,200 |
| 8 | 1 | 1.40–1.43 ms | 2.08–2.10 ms | 685–695 |
| 8 | 4 | 1.39–1.40 ms | 1.96–1.98 ms | 2,800–2,810 |
| 8 | 16 | 1.53 ms | 2.14–2.23 ms | 9,980–10,020 |
| 8 | 64 | 1.81–1.88 ms | 3.66–4.03 ms | 31,600–32,600 |

G3.2's cloud bound holds in every trial with one and four clients, and with 16 on one partition. With
16 on eight partitions, p50 is 0.03 ms over. With 64, p50 misses it everywhere. p99 misses it on one
partition, and in one trial of three on eight.

p50 has little room there. One client, with nothing to wait for, already takes 1.35–1.43 ms: 0.9 ms
for the disk and the rest for two trips over the network. With 64, the leader of the one partition
has 20% of its CPU idle, and its loop now and then stops for about 2 ms wherever it happens to be.
Agents' steps run on the same two vCPUs, so we take that for the scheduler giving them their turn.
We haven't traced it.

`833504e`, the last build we ran there, did about the same. With one client it took 1.27–1.32 ms at
p50 and 1.75–1.81 ms at p99, on one partition or eight. With 64 it did 34,100–35,300 commits a second
on one partition, with p99 at 3.7–5.1 ms, and 31,700–32,000 on eight, with p99 at 4.0–4.1 ms.

The disk is most of what is left with one client. A durable 4 KiB write to gp3 takes 0.9 ms at the
median and 1.3 ms at p99, because the volume is on the network. The [design](design/architecture.md)
assumes local drives with power-loss protection, which take microseconds.

`lazytime` keeps ext4 from recording each change of the journal's modification time. A build shortly
before this one, with 64 clients, in turn with it and without it:

| Partitions | `lazytime` | p50 | p99 | Commits/s |
|---:|---|---:|---:|---:|
| 1 | on | 1.68–1.71 ms | 5.22–5.26 ms | 34,400–35,200 |
| 1 | off | 1.79–1.81 ms | 5.26–5.29 ms | 32,300 |
| 8 | on | 1.99–2.00 ms | 5.32–5.48 ms | 29,700–29,900 |
| 8 | off | 2.05–2.08 ms | 5.52–5.68 ms | 28,600–28,700 |

That build still trimmed its logs on the node's loop, which took about 2 ms for each partition on all
three nodes at once. Moving that off the loop took p99 on eight partitions from 5.10–5.27 to
4.05–4.37 ms, in three runs each.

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
over. Every round committed 29,100–30,800 inputs a second, with p50 at 1.89–1.95 ms and p99 at
4.2–5.2 ms, and nothing was refused. Agents handle about 20,500 a second on these machines, so each
round then took 24–28 s to catch up, and every count was right. From the fourth minute on we sampled
each node every five seconds. Resident memory stayed between 620 and 777 MiB and didn't grow over
the last five minutes. A node's files grew to 3.9 GiB, since the archive keeps all history.

### Large events

The same machines with 1 MiB events, 10 s at a time, `ef5e675` and `79f23e0` in turn, twice each. In
between, a follower started to take 32 MiB of entries while its disk is busy, up from 256 KiB, and a
leader to send at most 16 appends ahead of the answers.

| Partitions | Clients | Build | p50 | p99 | Commits/s |
|---:|---:|---|---:|---:|---:|
| 1 | 8 | before | 582–595 ms | 0.88–0.99 s | 14 |
| 1 | 8 | after | 408–419 ms | 1.03–1.37 s | 17 |
| 1 | 64 | before | 9.61–12.97 s | 19.6–23.0 s | 5–6 |
| 1 | 64 | after | 2.55–2.79 s | 12.3–12.9 s | 15–16 |
| 8 | 64 | before | 2.25–3.16 s | 24.2–29.3 s | 7–8 |
| 8 | 64 | after | 1.78–1.93 s | 7.3–7.4 s | 21–25 |

The volume sets the limit now. It writes 125 MB/s, and each event is written several times: with its
entry, with the state it leaves behind, and again in the archive. Before, followers dropped hundreds
of appends in each run, and with 64 clients the leader closed its connections 37 to 61 times because
too much was waiting to be sent. With small events and 64 clients, the new limits made no difference
over 3%.

Kept up for a minute, with two tenants on eight partitions, this load leaves the volume seconds
behind: some journal syncs took 6–8 s. At first that cost partitions their leaders, and clients gave
up. We counted the times that a partition had no serving leader, in runs of a minute:

| Build | Change | Times in each run |
|---|---|---|
| `79f23e0` | | 22, 28 |
| `747eae0` | A follower answers heartbeats before its writes are on disk. | 8, 2 |
| `3331fcd` | The checkpoint thread writes the stores. | 2, 1, 2, 2 |
| `833504e` | A follower that takes no more entries still answers heartbeats. | 0, 0, 0, 0, 0 |

Without an answer to its heartbeats for a second, a leader steps down. The stores mattered because
Linux makes a write wait once too much is unwritten. That held up a node's main loop for up to 1.7 s,
and since `3331fcd` no turn of it took over 0.3 s. Small events gained too. With 64 clients on one
partition, p99 was 4.9–5.3 ms on `747eae0` and 3.7–4.8 ms on `833504e`, in five runs each, in turn.

### Memory at full load

The same machines and 64 clients, with two tenants on eight partitions. Each node and its workers ran
in a cgroup of at most 6 GiB without swap, which we sampled every two seconds. These are the highest
values on any of the three nodes, `3331fcd` for small events and `833504e` for large ones.

| | Small events, 7 minutes | 1 MiB events, 1 minute |
|---|---:|---:|
| Inputs | 11,901,479 | 1,062 |
| Inputs a second | 28,336 | 16–17 |
| p50, p99 | 1.92 ms, 5.93 ms | 2.03 s, 15.36 s |
| Resident memory of the node | 595 MiB | 2.14 GiB |
| Memory of its four workers together | 3 MiB | 22 MiB |
| Page cache | 2.6 GiB | 4.2 GiB |
| Peak of the cgroup | 3.30 GiB | 5.9 GiB |
| Files | 2.65 GiB | 5.0 GiB |
| Waiting in one partition's queue | 11.7 MiB | 23 MiB |

Nothing was killed for lack of memory. With large events the page cache fills the cgroup up to its
limit, and Linux drops some of it when the node needs the room. The queues were empty again once the
load ended. On one partition the same clients filled its queue to the 48 MiB where it stops taking
input. It stayed there for two minutes, and clients were told to try again 820,688 times.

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

This table and the next two are older than `3fd5b87`, which sends entries to followers while the
leader's disk is busy. We ran it in turn with `be8dabd`, three times each, on the same Mac in
low-power mode. With eight partitions and 4 to 64 clients the new one did 5–8% more commits a second.
With one partition it was within 2% for 1 and 64 clients, but did 6% fewer with 4 and 11% fewer with
16 (p50 of 790 µs instead of 708 µs). That is probably because a follower on a fast drive now starts
its sync with part of a batch.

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
and G3.2 doesn't say what rate counts as heavy. For v1 the [roadmap](roadmap.md#freeze-criteria)
counts 64 clients as heavy load.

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
| `COLOSSAL_LOAD_BYTES` | Pads each event, and with it each agent's state, to this size. |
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
- **Starting syncs in bursts, or up to five at once,** did 1–2% more on AWS.
- **Running workers at a lower priority** (`SCHED_IDLE` or nice 19) did 3–5% more on AWS on one
  partition and nothing on eight. p99 stayed where it was.
- **Writing the archive in paced 128 KiB pieces.** p99 with 64 clients on AWS rose from 4.8 to
  5.5 ms.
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
processes.

```sh
COLOSSAL_SNAPSHOT_MIB=1024 cargo test --release --test runtime \
  load::large_state_snapshot -- --ignored --exact --nocapture
```

### Recovery on three machines

On the [AWS machines](#three-machines-on-aws), with one partition of 1,000 agents. During a load we
killed a follower and started it again 15 s later. Once it had caught up we killed the other
follower, so the recovered one had to vote. The load went on, and every count was right at the end.

In the first run 64 clients sent small events and kept the partition's queue full. In the second one
client sent 1 MiB events, so that each agent held 1 MiB. It waited 150 ms after each, which makes the
partition log 12 MiB/s.

| | Small events (`3331fcd`) | 1 GiB of state (`daf80ab`) |
|---|---:|---:|
| Snapshot's metadata | 18.4 MiB | 1.1 MiB |
| Sent in | 36 ms | 8.7 s |
| Installed after | 207 ms | 15.8 s |
| Caught up after the restart | 3 s | 25 s |
| Resident memory at most, leader | 319 MiB | 387 MiB |
| Resident memory at most, follower | 337 MiB | 336 MiB |
| Store's file | 264 MiB | 2,082 MiB |
| All files at most, leader | 804 MiB | 5,662 MiB |
| All files at most, follower | 702 MiB | 6,457 MiB |

A follower keeps its old store until the new one is complete, so leave room for both. Most of the
other files are the archive, which keeps all history.

Before `daf80ab` the leader dropped the entries that follow a snapshot while it was still sending it.
In the same test the follower then copied the store twice, and 45 s after its restart it was still
330 entries behind and about to copy it again.

The leader keeps up to 256 MiB of its log for a follower. A partition that logs more than that during
the copy has to send another. Sending 1 MiB events as fast as the disks take them logs 25–27 MiB/s,
and the follower then copied the store again and again until the load ended.

## Cost of a step

The same counter in [Rust](../agents/counter) and [Go](../agents/counter-go): it reads its count,
makes one external call and writes the sum. Each timing covers 1,000 runs, and the ranges three runs
of the whole measurement. Workers ran under macOS's sandbox. They run steps in memory that stays
mapped (wasmtime's pooling allocator), without the copy-on-write snapshots that the design counts on.
The Mac was in low-power mode, where it is about 1.5 times slower.

| | Rust | Go |
|---|---|---|
| Wasm size | 27 KiB | 1,855 KiB |
| Compile, once per template and worker | 28–31 ms | 932–938 ms |
| Fresh instance, p50 / p99 | 3.8–4.0 / 7.2–7.4 µs | 132–133 / 140–145 µs |
| First step, p50 / p99 | 3.4–3.5 / 6.8–9.0 µs | 2.5–2.6 / 2.8–3.2 µs |
| Second step on a warm instance, p50 / p99 | 0.67–0.71 / 0.75–0.83 µs | 0.88–0.96 / 1.0–1.2 µs |
| Rebuild by replay, p50 / p99 | 7.2 / 10.9–13.5 µs | 134–136 / 143–147 µs |
| Linear memory of a waiting instance | 1,152 KiB | 2,368 KiB |
| Resident memory of a waiting instance | 70 KiB | 1,494 KiB |
| One invocation, end to end | 81–84 µs | 359–364 µs |

Without the pooling allocator, in the same session, a fresh Rust instance took 6.9–7.0 / 11.5–13.0 µs,
a rebuild 10.4–11.0 / 17.3–18.6 µs and an invocation 93–96 µs. Go gained about 4%.

- **Rebuild by replay** is a fresh instance plus the first step. A worker does this before each step
  that resumes an invocation, since workers keep no instances yet.
- **End to end** is two steps, each a round trip to the worker process, two journal syncs shared by
  1,000 agents, and the store reads and writes.
- An idle agent takes 371–373 bytes of memory, measured over 100,000 agents. Its state is on disk.
- One invocation takes 293 bytes of journal, in two entries that 1,000 agents share.

| Gate | Design | Rust | Go |
|---|---|---|---|
| G1.1 fresh instance, p99 | ≤ 10 µs | 7.2–7.4 µs | 14 times over |
| G1.6 overhead per resident agent | ≤ 150 KiB | 70 KiB | 10 times over |
| G2.2 invocation start, p99, with 64 KiB of state | ≤ 1 ms | 11–14 µs with a few bytes of state | 143–147 µs with a few bytes of state |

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
| During a 120 s load | 6 of 8 | 2,612,336 | 0 |
| The same, a later build | 5 of 8 | 3,162,657 | 0 |
| The same, with the fix below | 5 of 8 | 3,087,776 | 0 |
| The same, with the fix below | 5 of 8 | 3,133,505 | 0 |

In the second, the other two nodes led all eight partitions within 2.4 s of the last ping that the
machine answered, and the load went on. Each time we checked every agent's count, last value and
sequence with the machine off, with it back, and with another node killed, so that the recovered one
had to vote.

One of those checks failed, on `3fd5b87`. With the other node killed 6 s after the machine was back,
no partition had a leader for 16 s, until that node was running again. Every count was then right. The
remaining node was still using its connection from before the cut, and TCP can take a minute to find
out that such a connection is dead. Since `3d1e115` a node gives up on a peer it hasn't heard from for
5 s and dials again. The last two cuts are on that build. They passed every check, and all eight
partitions had a leader again within 2 s of the kill. Two speed trials on it, with 64 clients on eight
partitions, gave 32,200 commits a second with p50 at 1.83–1.85 ms and p99 at 3.57–4.12 ms.

The system logs show no shutdown before any of the cuts. An EC2 stop doesn't test a drive that loses
its own write cache, since the volume keeps what it has accepted.

### Backup and restore on AWS

The [recovery drill](storage.md#recovery-drill) on the [AWS machines](#three-machines-on-aws), at
`0f46b34`, with two tenants on eight partitions. We killed a cluster that had acknowledged 1,259,509
inputs, backed up each node, and restored each backup on another machine, with the node's ID and TLS
files.

| Step | Each node |
|---|---:|
| Files of the stopped node | 586–610 MiB |
| Backup | 9.0–9.1 s |
| Restore | 13.0–14.5 s |
| Replay of all 1,000 agents | 39–41 s |

The backups left the originals as they were. On each node replay ran all 1,259,509 steps again, and none
diverged. It reported up to 17 entries at the end of a partition as unverified, since the kill came
before the node had noted their commit. The restored cluster had every count right and took another
1,241,585 inputs. With one node killed, every count was right again and the other two took 1,077,975
more.

We did the same with two shorter loads, and every count was right each time:

- **From an older build.** `041e278` wrote version 2 journals with 141,122 inputs. This build backed
  them up, restored and replayed them, and went on. The older build then refused the restored node's
  journal, which was now version 3.
- **On three kernels.** The machines ran Linux 6.8, 6.12 and 6.17, and took 32,038 commits a second with
  p50 at 1.85 ms and p99 at 3.90 ms.

## Simulated agents

[`agents/workload`](../agents/workload) stands in for the kinds of agents people run, and
[`examples/workload`](../examples/workload) plays their users and fakes the model and tools they
call. The fake model takes 0.8 s and an exponential tail with a mean of 2.5 s. Each user sends an
event, waits for the answer, checks that the agent missed nothing, and pauses.

The [three AWS nodes](#three-machines-on-aws) held eight partitions and each kind had a tenant of its
own. Times are p50 and p99. Answers include up to a quarter of a second between a user's looks.

### Each kind alone

Every event finished. The runs took 45 to 60 seconds and then waited for the last answers.

| Kind | Agents | Events a second | Commit | Answer | What held it back |
|---|---:|---:|---:|---:|---|
| Chat, one model call with 32 KiB of history | 1,000 | 8.0 | 1.5, 3.6 ms | 17, 92 s | 16 calls at once per tenant and node |
| Tool loop, 24 calls | 100 | 0.7 | 1.9, 17 ms | 86, 130 s | The same |
| Answer streamed in 24 polls | 100 | 3.2 | 1.7, 4.3 ms | 28, 38 s | The same |
| Document, one reply of 1 to 4 MiB | 100 | 9.0 | 173 ms, 3.5 s | 4.4, 10 s | The drive, at about 120 MB/s |
| Computing, about 15 ms a step | 60 | 256 | 1.6, 4.1 ms | 37, 80 ms | The cores |
| Team, a message to the next agent | 1,000 | 3,262 | 1.5, 2.9 ms | 125, 244 ms | Its users' pauses |

- **Calls wait for a slot while the machine idles.** The first three kinds used 1–4% of the CPU.
  Leaders were spread unevenly too: one node made 59% of the chat's calls and another 13%.
- Beside the calls themselves, a loop of 24 that never waited for a slot took 0.14 to 0.25 s.
- **A tool loop writes far more than it says.** The model gets the whole transcript each round, and
  every request is journaled, so each loop left 8 MB on every node.

### All kinds together

870 agents: 400 chat, 60 tool loops, 60 streams, 20 documents, 30 computing and 300 in a team. With
six tenants on two cores, `0f46b34` kept only four workers and started about 17 new ones a second on
each node. Keeping up to 64 fixed that, for about 100 MiB more memory.

| | `0f46b34` | Up to 64 workers |
|---|---:|---:|
| Team, answer | 320 ms, 19.2 s | 26, 112 ms |
| Computing, answer | 573 ms, 2.6 s | 19, 82 ms |
| Tool loop, beside its calls | 12.0, 43.5 s | 0.17, 0.64 s |
| Stream, beside its calls | 7.9, 49.0 s | 0.10, 0.91 s |
| CPU | 54–76% | 10–17% |

40 more agents that crash, loop forever, hoard memory or write too much state left the others' events
intact, and every proper event they got finished as well.

**A noisy neighbour.** Beside 200 agents that never stop computing, a team of 50 waited 820 ms and
3.8 s for its answers. With tenants taking turns within a partition it waited 82 ms and 1.1 s. Now
each tenant has places of its own at the workers, and it waits 17 and 40 ms. Beside 100 agents that
loop until their fuel runs out, about 150 ms, it waits 39 and 166 ms.

### Faults

500 agents of the six kinds, with services and pauses ten times faster.

| Fault | Agents left waiting, before | Now |
|---|---:|---:|
| Leader killed for 30 s | 0 of 500 | 0, in the hour below |
| Leader frozen for 10 s, or cut off for 30 s | 0 of 500 | 0, in the hour below |
| Model and tools gone for 2 s | 181 | 0 |
| 30 calls, now 43, met a 500, a 429 or a dropped connection | 30 | 0 |
| 17 calls took 40 s | 17 | 17 |
| 6 replies over 8 MiB, 9 the agent couldn't read | 15 | 15 |

- After a kill the longest commit took 1.6 s. When the leader went silent instead, clients waited
  out their 10-second reply timeout. They now leave a node after
  [2 seconds of silence](semantics.md#network-and-retries), which we haven't measured on AWS.
- A call that took over 30 seconds, or a reply over 8 MiB, paused its agent until an operator stepped
  in. An agent that crashed on a reply lost that event, and its user wasn't told. Both
  [are told now](#every-event-accounted-for).
- **Too many open tool loops fail.** With 300 at once, 86 were ended: each holds its whole history
  until it finishes, and a partition has room for [64 MiB](limits.md). The nodes took up to 1.8 GiB.

### An hour of everything

835 agents: the mix above with 15 tool loops and 10 documents, and 20 agents that misbehave. One call
in 250 failed on its first attempt. The node that led most was killed at 15 minutes, frozen at 25 and
cut off at 35, and at 45 the model and tools went away for 2 s.

- Users checked 1,133,757 finished events, and none was lost, repeated or skipped. One agent of the 835
  was left waiting: its model's reply broke off after 16 s, and a second attempt ran past 30 s.
- Commits took 1.5–1.9 ms at p50 for proper agents. The longest took 1.4 s after the kill, and about
  10 s after the freeze and the cut.
- Two nodes ran the whole hour again from their own logs: 2,391,940 steps, and each gave the same
  result. The third had caught up from snapshots after the faults, so its log has gaps.
- A node's memory rose for about 45 minutes, to 786 MiB at most, while each partition filled its window
  of 100,000 requests and its store's cache. In a second run, five times faster and without documents
  or faults, it stopped rising after 10 of the 15 minutes and then stayed between 592 and 706 MiB. All
  of that run's 2,242,651 events finished.
- Each node kept 7.5–7.9 GiB of files and wrote about 70 GiB to its drive.
- **Leaders didn't spread out again.** By the end one node led nothing and another made 84% of the
  calls. The wait of a chat for a call slot rose from about 2 s at p50 to 31 s. Nodes now
  [hand leaders back](semantics.md#partitions-and-delivery), and we haven't run the hour again since.

### Every event accounted for

The kernel now tells an agent that its call failed, and says in the agent's state when an event
failed. So the users count how each event ended. One is stuck if it has neither an answer nor a
failure in half an hour, divided by the speed, or in a minute if that is longer. Only the kernel can
have lost it.

These runs are from the Mac, at `fd0b420`, with three nodes. A node that led partitions was killed
halfway and restarted 3 or 4 s later.

| Run | Answered | Answered with a failed call | Failed | Refused | Stuck |
|---|---:|---:|---:|---:|---:|
| 224 agents of all seven kinds for 60 s, ten times faster, 2% of calls meet a fault | 16,247 | 55 | 470 | 0 | 0 |
| 308 agents for 50 s, three times faster, 6% of calls slow and 2% with another fault | 6,773 | 35 | 121 | 0 | 0 |
| 250 tool loops and a team of 20 for 40 s in one partition, 20 times faster | 7,502 | 0 | 0 | 307 | 0 |

- Of the failed events, 558 are the misbehaving agents' own. The other 33 are agents that crashed on a
  reply they couldn't read. Four runs with such replies kept the services' totals, and each had exactly
  as many of them as crashes.
- The driver and agents of `b7c1f73`, on the same kernel and with similar faults, called 46 agents
  stuck, one for each reply that was over 8 MiB or unreadable.
- **Two of twelve runs stalled.** Twenty seconds or more after the restart, every partition went 4 to
  5 s without an answer in one run, and many clients over 10 s in the other. The first lost nothing.
  The second ended the driver, which now waits for a leader. Other builds and tests were using the Mac.
- We couldn't make a run stall again. The likely cause is that a node waited for each worker process to
  start, up to 10 s, and did nothing else. With a worker program that takes 1.5 s to start, a small mix
  finished 31 events in 38 s, and in each kind half of them took over 27 s to commit, as nodes kept
  losing their partitions. Nodes don't wait any more. The same mix, with the same kill, then finished
  4,077, and its longest commit took 1.2 s.

To compare with the tables above, note what has changed in the agents since:

- A computing event takes ten times the work, over 95% of a step's fuel and about 120 ms on the Mac.
  In the mix `all` its users pause ten times as long. `9bb6088` still has the short steps.
- A slow call takes 15 times as long as it would have, up to five minutes for the model. It took 40 s
  at any speed.
- A stream is one model call, whose answer comes in 100 pieces over 4 to 30 s. Its user reads it
  [as it arrives](semantics.md#watching-a-reply). It used to be 24 calls.
- A misbehaving agent handles its event when its user asks again. It used to get a bad event and a
  proper one together.
- The times and `done` leave out events that were answered with a failed call.

## Three-machine procedure

Use the [Linux preflight and trial procedure](linux-checks.md) with three named machines and separate
drives. It uses mutual TLS, records the host and build, and checks acknowledged inputs after a
machine goes down. Publish the hardware, where the clients ran, and every trial, including the ones
that failed. We ran it [on AWS](#three-machines-on-aws), and nobody has run it on bare metal.
