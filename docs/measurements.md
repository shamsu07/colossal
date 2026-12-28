# Measurements

What the current build does, how to measure it again, and what the numbers can't tell you. Older
results are in this file's git history.

All of it was measured in December 2026. The [cloud numbers](#three-machines-on-aws) come from four
AWS machines, and the rest from one Apple M5 Pro with 15 cores and 24 GiB, running macOS 27,
Rust 1.98.1, Go 1.26.5 and wasmtime 51. **The Mac's numbers say nothing about bare metal
or the cloud.**

## Commit latency

We aim for commits within 1.5 ms at p50 and 4 ms at p99 in the cloud, and within 100 µs and
250 µs on bare metal, at light and at heavy load. Heavy means 64 clients that each send again as soon
as they are answered.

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

The cloud target holds in every trial with one and four clients, and with 16 on one partition. With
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
median and 1.3 ms at p99, because the volume is on the network. Local drives with
power-loss protection take microseconds.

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
a scratch build. On these volumes that takes 14 µs at the median and 26 µs at p99. Drives that
keep their cache through a power cut take 1–10 µs.

| Partitions | Clients | p50 | p99 | Commits/s |
|---:|---:|---:|---:|---:|
| 1 | 1 | 124 µs | 304–308 µs | 7,500–7,700 |
| 1 | 4 | 204 µs | 447–453 µs | 18,300–18,400 |
| 1 | 16 | 329–336 µs | 707–709 µs | 43,800–44,900 |
| 1 | 64 | 0.90–0.92 ms | 1.79–1.84 ms | 64,700–66,300 |
| 8 | 1 | 128 µs | 310–325 µs | 7,200–7,300 |
| 8 | 64 | 0.96–0.97 ms | 2.57–2.65 ms | 56,800–57,800 |

Every row is outside the bare-metal target: with one client by 24–28 µs at p50 and 54–75 µs at p99.
A client sends again as soon as it is answered, so with 64 of them the median is about 64 divided by
the rate: 100 µs would take some 640,000 commits a second. One event loop per node is far from that.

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
mapped (wasmtime's pooling allocator), without copy-on-write snapshots.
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

| | Target | Rust | Go |
|---|---|---|---|
| Fresh instance, p99 | ≤ 10 µs | 7.2–7.4 µs | 14 times over |
| Overhead per resident agent | ≤ 150 KiB | 70 KiB | 10 times over |
| Invocation start, p99, with 64 KiB of state | ≤ 1 ms | 11–14 µs with a few bytes of state | 143–147 µs with a few bytes of state |

Go's extra cost is start-up: instantiating a 1.9 MB module and starting its runtime, for every fresh
instance. Starting from a snapshot taken after start-up would avoid it.

To run it (it needs Go 1.24 or later):

```sh
cargo test --release cost -- --ignored --nocapture
```

## State of the new kernel

`colossal-core` and `colossal-store` together, on one thread, with neither a log nor a network: each
record is encoded, read back and applied, and a second thread writes checkpoints. 100,000 agents in
three nested boundaries, messages of 100 bytes, 1 GiB for changes and 1 GiB for redb's cache. The
ranges are three runs of 25 December, before names, walls, tools and people were rules of the core. The
same test is slower since. One run on 27 December, at a load average of 5, did 96,000 messages alone a second, 36,000
with the step that each sets off, and 11,000 steps that take ten messages.

| | Each second | Encode and read back | Read what the step is given | Apply | Checkpoints, on their own thread |
|---|---:|---:|---:|---:|---:|
| Messages alone | 120,000–138,000 | 0.3–0.4 µs | | 6.8–7.8 µs | 5.7–7.5 µs |
| Messages, each with the step it sets off | 52,000–55,000 of both | 0.6–0.7 µs | 3.8–4.1 µs | 13.6–14.4 µs | 1.9–2.5 µs |
| Steps that take ten messages | 31,000–32,000 | 0.5 µs | 7.2–7.6 µs | 23.1–24.3 µs | 14.1–15.0 µs |
| Requests forgotten after an hour | 361,000, in one run | | | 2.3 µs | |

On an AWS `m7i-flex.large` (2 vCPUs, x86-64, Linux 7.0) one run did 45,000 messages alone a second, 22,000 with the
step that each sets off, and 12,000 steps that take ten messages.

- **Applying is mostly looking up rows.** In a profile of messages with their steps, 28% of it read
  rows, half of that from redb. 14% put changed rows into the tree in memory, 12% deleted rows, and
  9% went through ranges of them. Comparing keys, spread over all of these, was 22%.
- **Memory for changes decides what a checkpoint costs.** With 256 MiB for changes and as much for
  the cache, a million messages took 20 checkpoints and 12–18 µs of the second thread each, and the
  first thread waited for it: 53,000–76,000 a second, while the Mac was building other things.

- **Rows in memory are small, and the largest are shared.** Rows are moved and compared all the time, and each takes
  as much room as the largest kind. Since the heads of agents and boundaries and the doors in keys are kept apart, a
  key with its row takes 304 bytes instead of 656. A message with its step reads 60 rows, 43 of them the heads of one
  agent and the three boundaries around it, so a head that is read is shared instead of copied. Reading each head only
  once for a record brought nothing, since the store keeps close at hand what was just read.

  | Making 100,000 agents, and 300,000 messages with a step each | Instructions |
  |---|---:|
  | Heads and doors inside of rows and keys | 288 billion |
  | Kept apart | 247 billion |
  | And shared | 200 billion |

  Instructions hardly depend on how busy the Mac is. The most memory that is taken does, since it goes by when the
  checkpoints come: the same program took 0.8 to 1.6 GB. (The middle of three runs each on 27 December.)

- **Deleting a boundary keeps nobody waiting for long.** With 10,000 sleeping agents in it, all of them on disk, the
  longest of its ticks takes about 1 ms, and about the same with 40,000. Before the store kept where nothing is left,
  the last tick took 2 ms and 8 ms. (Five runs each on 27 December, load average 8 to 10, without those that something
  else interrupted.)

A million agents that sleep after their first step, with their requests forgotten:

| | |
|---|---|
| On disk, in a fresh copy | 285 bytes each, as before: redb rounds its file up |
| On disk, in the file that grew | 2,281 bytes each: redb doubles a file as it grows, and keeps the room of what is gone |
| Sent for a copy | 170 bytes each, and 2.7 s for all of them. It was 224 before limits that are none took a byte each |
| Time to open | 3–6 ms, and 6–13 ms after a crash |
| Memory after opening | 1.1–1.6 MiB |

**What is free in redb's file.** redb 5.0.1 by itself on the Mac, with 240 to 1,040 MB of rows that were put, replaced
and deleted at random, or for a quarter of the agents at once:

- Its pages took 1.67 to 1.80 bytes for each byte of rows of mixed sizes. When all rows were about as long, between 60
  and 5,000 bytes, it was 1.38 to 1.97, but for one case: 2.44 after two of three rows of 1,500 bytes were gone. With 40
  bytes it was up to 2.07. A server takes it to be 2, and so it can think that more is free than there is.
- The file never shrank: 2,282 MB of it were left with 403 MB in use.
- redb can count its free pages, but goes through the whole tree for it. That took 0.2 s for each GB in the system's
  cache. On a disk with 3,000 reads of 4 KB a second it would be over a minute.

To run it:

```sh
cargo test --release -p colossal-store --test cost -- --ignored --nocapture --test-threads 1
```

### What the log takes

The [rig](../engine/README.md) ran a job of 80 tool calls in two turns on each of four unchanged frameworks, against a
made-up provider. The tools answered with pieces of this repository's files. A hook that isn't in the tree wrote the
leader's records down. Without the program's code, as they were before they were packed and as they are now:

| | Requests | Longest | A request to a model | An answer | A round with all its records |
|---|---:|---:|---:|---:|---:|
| Vercel AI SDK | 67 | 49 KB | 22.2 KB → 403 bytes | 1,156 → 567 bytes | 25.9 → 2.4 KB |
| Anthropic SDK | 71 | 40 KB | 9.6 KB → 560 bytes | 1,087 → 539 bytes | 12.8 → 2.3 KB |
| LangGraph.js | 68 | 41 KB | 20.0 KB → 383 bytes | 1,099 → 542 bytes | 23.7 → 2.2 KB |
| OpenAI Agents SDK | 67 | 64 KB | 28.4 KB → 445 bytes | 1,811 → 686 bytes | 33.6 → 2.7 KB |

With five tools called at once in each round, requests take 764, 1,345, 792 and 846 bytes, since five answers are new in
each. With larger answers from the tools the longest requests had 50 to 85 KB and took 420 to 520 bytes.

- **All records of a round together shrink by 11 to 12 times, and by 5.5 with the Anthropic SDK.** With five tools a
  round it is 9 to 10 times, and 2.7. What is left is mostly answers. They are new, and squeezing them alone halves
  them. The Anthropic SDK's requests were short before: it keeps the conversation with the provider and sends all of it
  only when that is gone.
- **Packing a request takes 10–13 µs at the median and unpacking it 4.5–6 µs,** with the reading of the rows, in three
  runs. The slowest took 50 and 19 µs. An answer takes 5–6 and 2.4 µs. The code of a program, 1–2.4 MB, takes 2–5.6 ms
  and 0.5–1.4 ms, and 6 MB take 17–22 and 3–3.6 ms.
- **Small records cost a little more than before.** In turns with the build without packing, on a busy Mac, a message of
  100 bytes took 0.9–1.1 µs more to encode and 0.3 µs more to read back, and a step that takes ten messages 4–7 µs and
  0.5–0.9 µs. Applying them took as long as before, within the noise of that Mac.
- **zstd against the old request beat our own copy ranges.** Ranges with zstd or LZ4 behind them took 13–35% more
  bytes and as long to unpack. zstd's level 3 saved another 5% for twice the time.

### The rules alone

`colossal-core` on rows in memory, as the median of 2,000 to 20,000 times. An agent has 20 values of 1 KB, and a turn
of two steps with a model call between them.

| | |
|---|---:|
| Make an agent with a message | 9–11 µs |
| Read what a step is given | 2.3–2.5 µs |
| Apply its first step, with 20 values and a call | 23–25 µs |
| Apply an answer | 7.2–7.6 µs |
| Apply its last step, which makes the values permanent | 33–35 µs |
| Apply a step that sets one value, 3 deep and 16 deep | 7.9 and 16.2 µs |

In a tree that is 16 deep:

| | |
|---|---:|
| May an agent write to another, at the end of another branch | 6.5 µs |
| May a person at the top do something at the bottom | 1.0 µs |
| Which tool covers an address, if it was handed down from the top | 3.3 µs |

To run it:

```sh
cargo test --release -p colossal-core --test rules cost -- --ignored --nocapture --test-threads 1
```

### Three nodes in one process

`colossal-node` three times on one thread, which does the work of all three, carries their encoded
messages and writes their journals without waiting for the disk. 10,000 agents get messages of 100
bytes, and each message sets off a step that keeps 100 bytes. A message and a step's result are a record
each. The ranges are six runs of `a633f4c` and `7bed09f` on 28 December, on the Mac, with a load average of 2 to 3.

| Messages at once | Records each second | The leader takes in a committed record | It looks up a step's job |
|---:|---:|---:|---:|
| 1 | 13,500–14,400 | 10.6–10.9 µs | 2.7–2.8 µs |
| 10 | 31,000–31,600 | 9.0–9.2 µs | 2.6–2.7 µs |
| 100 | 33,200–33,500 | 9.3–9.4 µs | 2.9–3.0 µs |
| 1,000 | 32,300–32,800 | 9.5–9.6 µs | 3.1–3.3 µs |

- **A record costs a third more than on 26 December.** `6296d06` still does 45,000 records a second on the same day, with
  6.9 µs and 2.1 µs. Doors, names and bounds (`98047f6`) added 3.1 µs to a record and 1.2 µs to a job, and people, keys
  and limits (`9258d64`) another 1.5 µs and 0.4 µs. Others added 1.3 µs until `ec53ea4` won back 3.5 µs, and nothing
  has changed since. Of the work that a profile sees while the nodes take in records, 96% is applying them, and over a quarter of that is comparing keys.
- **Asking at each step how often its program was made anew** (`times_rebuilt`) costs 0.5 µs of a step at most. Without
  it a leader takes 9.2 µs in place of 9.3, and the three do 0.2% more records.
- **From a committed message to its job, a leader takes about 12 µs.** Taking the record in means applying
  it, answering whoever sent it, noting what it sets off and passing on Raft's messages.
- **A boundary that goes on keeps nobody waiting.** The leader then looks for what stood still in it, among all that
  waits in the agents of the same customer. With 100,000 of those, that took 49 to 82 ms in one go, however small the
  boundary. Now it looks at 200 in each round of its loop, which takes 0.11 to 0.17 ms. (Three runs each on 27 December,
  load average 8 to 10.)

- **Turns between customers cost next to nothing.** With 100,000 agents that wait for a job, choosing the next
  one and putting it back in line takes 0.08 µs if they are of one customer, and 0.33–0.37 µs if they are of 10,000. The
  test above takes 0.8% more instructions than with one line for all. (27 December, load average 6 to 13.)
- **This is a ceiling for the kernel's own work, not a rate of a cluster.** Disks, a network and workers
  come on top, and three machines share out what one thread did here.

```sh
cargo test --release -p colossal-node --test cost -- --ignored --nocapture
cargo test --release -p colossal-node --lib cost_of_turns -- --ignored --nocapture
```

## Cost of a worker

A worker of the new kernel (`crates/worker`) runs JavaScript in one engine that all of them share, on
wasmtime 48. "New" is from handing the pool a job to its answer when a process has to start for it, and
"kept" when its worker is there already. Each is the median, of 50 and of 500 runs. The agents are those
in `engine/`, and the step only takes a message in.

The Linux machine is an AWS m7i-flex.large with 2 vCPUs and 8 GB: x86-64, Ubuntu 24.04, kernel 7.0, glibc 2.39.

| | Its start | Made in | Mac, new | Mac, kept | Linux, new | Linux, kept |
|---|---|---|---|---|---|---|
| The engine of the tests | | | 9.2 ms | 0.03 ms | 0.99 ms | 0.05 ms |
| One line | 2.8 MiB | 35 ms | 9.8 ms | 0.14 ms | 1.58 ms | 0.30 ms |
| By hand, with zod | 5.5 MiB | 52 ms | 10.2 ms | 0.33 ms | 2.37 ms | 1.02 ms |
| Vercel AI SDK | 10.9 MiB | 96 ms | 10.0 ms | 0.38 ms | 2.35 ms | 0.98 ms |
| Anthropic SDK | 12.9 MiB | 107 ms | 11.3 ms | 1.3 ms | 5.16 ms | 3.83 ms |
| LangGraph.js | 26.0 MiB | 221 ms | 13.7 ms | 3.1 ms | 10.51 ms | 8.88 ms |
| OpenAI Agents SDK | 29.1 MiB | 288 ms | 10.2 ms | 0.41 ms | 2.31 ms | 0.92 ms |
| Deep research | 133 MiB | 1.0 s | 11.7 ms | 0.93 ms | 3.57 ms | 2.21 ms |

- **Steps share the pages of their start** and copy only those that they write to. This is what that brought in a
  kept worker on the Linux machine:

  | | One line | zod | AI SDK | Anthropic | LangGraph.js | OpenAI | Deep research |
  |---|---|---|---|---|---|---|---|
  | All copied | 1.07 ms | 2.40 ms | 4.08 ms | 7.69 ms | 17.69 ms | 13.01 ms | 65.67 ms |
  | Shared | 0.30 ms | 1.02 ms | 0.98 ms | 3.83 ms | 8.88 ms | 0.92 ms | 2.21 ms |

- **What is left is touching memory for the first time, and JavaScript.** On Linux in a virtual machine on the Mac,
  the first message to the one line took 0.10 ms and 122 page faults, and a second one to the same program 0.01 ms.
  With LangGraph.js it was 3.7 ms and 2.0 ms. To map all pages in advance took as long as it saved.
- **A new worker is slow on the Mac because of macOS:** `sandbox-exec` takes 5.5 ms to start even
  `/usr/bin/true`, and the program starts twice. Linux locks a worker down without either. We stop if a start
  takes over 2 ms there.
- **2,000 idle workers** had 376 KiB each on the Linux machine, where the limit is 1 MiB. On the Mac it was 2.8 MiB,
  counting what they share in each of them. What is a worker's own there was 1.5 MiB, in pages of 16 KiB.
- The program is 1.7 MB on macOS and 1.3 MB on Linux (arm64, static, stripped), without the compiler.

[Linux checks](linux-checks.md#the-new-worker) has the commands.

### From a job to its record

What the core gives a step becomes texts, a kept worker runs the turn so far again and then the step, and what
the program asked for becomes the core's record (`crates/steps`). A turn with one call after another, on the
same Mac while it was busy with other builds. Each is the median of three runs of 101:

| Answers before in the turn | 0 | 10 | 50 |
|---|---|---|---|
| By hand, with zod | 0.7 ms | 3.5 ms | 28 ms |
| Vercel AI SDK | 2.0 ms | 24 ms | 65 ms |

It grows with the turn because all of that runs again. In the slowest run, one step in ten took longer than 73 ms
by hand and 121 ms with the AI SDK after 50 answers.

```bash
cd engine/rig && cargo run --release cost budget ai-sdk
```

## Cost of a call

A gateway of the new kernel (`crates/gateway`) with 1,000 open calls to a provider on the same machine, over plain
HTTP, in three runs:

| | |
|---|---|
| Until the provider had all requests | 97 to 126 ms |
| Until the node had all answers, once they were sent | 22 to 25 ms |
| Threads | 1,001 |
| Memory for each open call | 89 KiB, on top of 1 MiB |

A call with TLS has another 32 KiB of buffers, which is not measured. macOS counts memory in pages of 16 KiB,
so Linux should need less.

```bash
cargo test --release -p colossal-gateway --test pool -- --ignored --nocapture
```

### While owners wait for a gateway

A machine has at most 500 gateways, and whoever has none waits. The loop of the server hands out calls and places in
each round, and asks the system in each what is new. Here 500 owners have a gateway that is busy, and others with a
call wait. Three runs of `7bed09f` on the Mac on 28 December, with 5,000 rounds each and a load average of 2 to 3.

| | A round, p50 | p99 | Asking the system, p50 |
|---|---:|---:|---:|
| No gateways | 0.1 µs | 0.1–0.2 µs | 12 µs |
| 500 gateways, nobody waits | 0.04 µs | 0.1–1 µs | 63–65 µs |
| 1,000 owners of one customer wait | 3.1 µs | 4–15 µs | 62–64 µs |
| 9,000 more of 100 customers wait | 28 µs | 35–37 µs | 63 µs |

A round looks at 20 owners at most, so it doesn't matter how many more wait. The 500 connections cost more than those
who wait.

```sh
cargo test --release -p colossal --lib rounds_while_owners_wait -- --ignored --nocapture
```

## Cost of the door

The new kernel's door (`crates/door`) in front of a node that answers at once, over plain HTTP on one machine, with
a load average of 9 to 10. "Nothing" is a program that answers each request with fixed bytes, so it shows what the
system and the client take. Each client sends its next small message once the last one is accepted. The ranges
are three runs of 80,000 messages.

| Clients | Nothing, p50 | A door, p50 | A door, p99 | Messages a second |
|---:|---:|---:|---:|---:|
| 1 | 11–12 µs | 28–29 µs | 73–87 µs | 26,700–33,400 |
| 8 | 32–66 µs | 77–119 µs | 116–387 µs | 61,500–101,400 |
| 64 | 448–501 µs | 592–715 µs | 1.1–1.3 ms | 85,600–102,300 |

- **The door takes about 17 µs of a message** when it has nothing else to do. It would stop us at 300 µs.
- With 64 clients the requests wait for each other, since a door has one thread.

With 10,000 connections, each of which waits for a reply, the door needs for one of them:

| | Memory | All 10,000 are open after |
|---|---:|---:|
| Plain | 39 KB | 0.3–0.5 s |
| TLS 1.3 | 46 KB | 2.2–2.8 s |

The system's own buffers for a connection aren't in it. All of this is from the Mac, and none of it from Linux yet.

```sh
cargo test --release -p colossal-door --test door cost_of_a_small_message -- --ignored --nocapture
cargo test --release -p colossal-door --test door cost_of_waiting_without_tls -- --ignored --nocapture
cargo test --release -p colossal-door --test door cost_of_waiting_over_tls -- --ignored --nocapture
```

### Until a message is accepted

Three servers of the new kernel on one Mac with 1,000 agents, beside three nodes of 0.1.0's kernel, which is still in
this tree and has one partition here. Each client sends its next message once the last one is accepted, which is when two
machines have it on disk. Each message sets off a step. Two runs each of `7bed09f` on 28 December, with batches of five
seconds and a load average of 2 to 3. "Turns" are messages a second with all their steps done.

| Clients | 0.1.0, p50 | p99 | Commits a second | New, p50 | p99 | Accepted a second | Turns |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 7.0 ms | 10–12 ms | 139–149 | 11.2–11.4 ms | 16–17 ms | 90–91 | 82 |
| 4 | 15–19 ms | 27–32 ms | 205–260 | 16–21 ms | 27–33 ms | 190–245 | 171–221 |
| 16 | 14–18 ms | 26 ms | 875–1,060 | 17–18 ms | 31–33 ms | 848–865 | 764–779 |
| 64 | 15–17 ms | 28–32 ms | 3,670–3,980 | 18–20 ms | 31–36 ms | 3,070–3,430 | 2,760–3,080 |
| 256 | | | | 23–24 ms | 132–137 ms | 8,830–9,150 | 7,630–8,170 |

The same with JavaScript:

| Clients | p50 | p99 | Accepted a second | Turns |
|---:|---:|---:|---:|---:|
| 1 | 15–16 ms | 23–26 ms | 64–65 | 58–59 |
| 4 | 20 ms | 33–34 ms | 192–197 | 173–178 |
| 16 | 19–20 ms | 33–35 ms | 767–813 | 692–734 |
| 64 | 23 ms | 36–38 ms | 2,680–2,690 | 2,380–2,420 |
| 256 | 18–21 ms | 175–191 ms | 9,850–9,970 | 2,610–2,740 |

- **A client alone seems to wait for the step of its last message too,** which is saved a moment after the next message
  has come, on the drive that all three machines share. If the client waits 2 ms before it sends, p50 is 6.5 ms. Why
  the same doesn't hold up 0.1.0 isn't known.
- With 64 clients the new kernel takes 15% fewer messages than 0.1.0. Where that goes isn't known either. The tests aren't
  quite the same: here a message goes to any of the machines, and there to the leader.
- **JavaScript comes to about 2,700 turns a second,** and the made-up engine to 8,000. More messages than that wait.
  [On AWS](#the-new-kernel-on-three-machines) it is the processors of the leader that give out.

```sh
cargo test --release --test server how_long_messages_take
cargo test --release --test server how_long_messages_to_javascript_take
COLOSSAL_LOAD_DEPTH=0 cargo test --release --test runtime load::load -- --ignored --exact --nocapture
```

### The new kernel on three machines

`886cc56` on 28 December, with [the procedure](#three-machines-with-the-new-kernel), on the same machines as
[0.1.0](#three-machines-on-aws): `m7i-flex.large` with 2 vCPUs, gp3 volumes, Ubuntu 24.04, kernel 7.0.0-1021-aws. All goes
through the doors with TLS. The clients send to all three machines, and the agents run JavaScript. This is the second of two
runs. Those numbers of the first that were noted differ by up to 15%, and p99 by up to 40%.

| Clients | Accepted, p50 | p99 | A second | Turns | Reply, p50 | p99 | A second |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 2.4 ms | 3.7 ms | 401 | 397 | 4.0 ms | 5.3 ms | 246 |
| 4 | 4.4 ms | 7.1 ms | 887 | 813 | 5.0 ms | 6.8 ms | 765 |
| 16 | 5.3 ms | 7.9 ms | 2,995 | 822 | 9.8 ms | 18 ms | 1,595 |
| 64 | 8.2 ms | 12 ms | 7,792 | 822 | 38 ms | 159 ms | 1,629 |
| 256 | 19 ms | 41 ms | 12,668 | 802 | 149 ms | 160 ms | 1,707 |

- **This misses the [target](#commit-latency) of 1.5 ms at p50** with any number of clients. 0.1.0 took 1.35 ms with one
  client and 1.7 ms with 64. It has no doors, and its agents are small programs in Rust, so not all of the difference is the
  kernel's. How much is hasn't been measured.
- **Since `d87b507` a message doesn't wait for a round of the majority before its own.** The table is from before, when the
  door had its sender looked up in rows that a majority had just confirmed. How much that saves here hasn't been measured.
  In a model on one Mac, where a write sleeps for 0.9 ms and a message between machines for 0.15 ms, p50 fell from 1.9 to
  1.6 ms with one client, from 2.2 to 1.9 ms with four, and from 8.1–8.6 to 6.4 ms with 64.
- **What is left is one write, the network and two short waits.** With four clients in that model, the leader answers its
  own door after 1.5 ms: 0.9 ms for the write at a follower, 0.2 ms to it and 0.2 ms back, and 0.2 ms until that write may
  begin, since they are spaced by a third of a millisecond. Another machine's door takes 0.5 ms more, for the way to
  the leader and back.
- With four clients it took 1.9 ms longer here than in the model, whose processors were free. The leader's were not: it did
  813 turns a second then, about as many as it can. So messages probably wait for the workers there, but nobody has
  tried it without them.
- **Turns end at about 820 a second, because only the leader runs steps,** and its two processors are busy. Each turn here
  has two steps, with a timer of 5 ms between them. Agents that answer in one step come to 1,700. A follower uses
  a quarter of one processor, and otherwise waits for its drive.
- **Giving a worker fresh memory costs more than the JavaScript.** Of the leader's work while turns are worked off, workers
  take 52%: 28% in Linux, mostly for memory that is mapped, copied at the first write and given back at each step, 19% in
  the engine, and 4% in the worker's own code. The server's loop takes 29% and its writing threads 11%.

### From a message to its reply

Servers of the new kernel as programs of their own, all on one Mac, with doors, workers and disks. Each client talks
over plain HTTP to an agent of its own, which repeats the message, and sends the next one once it has the reply.
The made-up engine shows the kernel alone. Two runs each of `7bed09f` on 28 December, with a load average of 2 to 3.

| Machines | Clients | Made-up engine, p50 | p99 | Replies a second | JavaScript, p50 | p99 | Replies a second |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 1 | 8 ms | 14–19 ms | 114–127 | 8 ms | 14–18 ms | 112–115 |
| 1 | 4 | 28–30 ms | 37 ms | 134–142 | 24–28 ms | 29–39 ms | 138–165 |
| 1 | 16 | 24–35 ms | 30–42 ms | 454–678 | 24–34 ms | 40–42 ms | 466–617 |
| 1 | 64 | 26–38 ms | 33–42 ms | 1,689–2,499 | 24–30 ms | 31–42 ms | 2,086–2,581 |
| 3 | 1 | 14 ms | 20–21 ms | 65–69 | 14–15 ms | 18–19 ms | 68–70 |
| 3 | 4 | 37–40 ms | 61–62 ms | 98–107 | 31–33 ms | 50–54 ms | 119–126 |
| 3 | 16 | 29–37 ms | 52–63 ms | 407–527 | 26–28 ms | 48–49 ms | 543–574 |
| 3 | 64 | 44–49 ms | 72–87 ms | 1,287–1,435 | 33–35 ms | 58–60 ms | 1,723–1,846 |

- **Most of it is the disk.** The message has to be on it before the turn begins, and the turn before the reply goes
  out. One sync took 3 to 4 ms on this Mac, and 9 to 12 ms if four programs asked for one at once. All machines
  share that disk here, so three of them say nothing about three computers.
- With four clients a reply takes longer than with one, since several writes are on their way at once.
- The engine makes no difference that shows beside the disk.

```sh
cargo test --release --test server how_long_replies_over_http
cargo test --release --test server how_long_replies_from_our_engine
```

### What people read

A machine reads for people in the loop that also does everything else, so it reads for at most 2 ms at a time, and
then goes on. These are single reads among 50,000 agents, right after the store was opened and again, with a load
average of 4.

| Read | At first | Again |
|---|---:|---:|
| An agent | 230 µs | 2 µs |
| A page of 100 agents | 471 µs | 151 µs |
| A page of what is stuck, where all agents sleep | 541 µs | 344 µs |
| The same where all ask someone | 462 µs | 339 µs |
| Why an agent waits | 100 µs | 5 µs |
| An agent that asks questions of 7 MB, of which 1 MB is shown | 515 µs | 180 µs |
| 900 items of 1 KB from a list | 2.1 ms | 1.5 ms |

```sh
cargo test --release --lib server::desk::cost -- --ignored --nocapture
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

The [three AWS nodes](#three-machines-on-aws) ran `a23ba42` and held eight partitions, and each kind
had a tenant of its own. Times are p50 and p99. Answers include up to a quarter of a second between a
user's looks. "Before" is the first build that ran these agents, which made 16 calls at once for a
tenant on each node.

An event ends answered or failed, and the agent's state says which. One is stuck if it has neither in
half an hour, divided by the speed, or in a minute if that is longer. Only the kernel can have lost it.
**No event was stuck in any run below.**

### Each kind alone

The runs took 45 to 60 seconds and then waited for the last answers.

| Kind | Agents | Events a second | Commit | Answer | Before |
|---|---:|---:|---:|---:|---:|
| Chat, one model call with 32 KiB of history | 1,000 | 19.4 | 1.7, 4.0 ms | 2.6, 13.6 s | 8.0 a second; 17, 92 s |
| Tool loop, 24 calls | 100 | 0.9 | 2.2, 6.5 ms | 43, 63 s | 0.7 a second; 86, 130 s |
| Answer streamed over 4 to 30 s | 100 | 4.4 | 1.8, 6.0 ms | 8.6, 41 s | |
| Document, one reply of 1 to 4 MiB | 100 | 14.7 | 80, 557 ms | 1.4, 4.5 s | 9.0 a second; 4.4, 10 s |
| Computing, about 150 ms a step | 60 | 31 | 1.5, 5.8 ms | 1.6, 3.8 s | |
| Team, a message to the next agent | 1,000 | 3,091 | 1.7, 2.8 ms | 144, 257 ms | 3,112 a second; 143, 260 ms |

- For the team, both builds ran three times in turn on the same day. The new one is under 1% slower.
- Calls no longer wait for a slot. Chats, loops and streams now take as long as the model and tools
  do, on 1–3% of the CPU. Documents wait for the drive, and computing for the cores.
- A stream's user reads the first words after 161 ms, 325 ms at p99.
- Beside its calls, the kernel adds 2 ms to a chat, 31 ms to a stream and 124 ms to a loop of 24. At
  p99 it added 3 to 17 s in these runs. About 30 s after a cluster starts, partitions
  [move to the nodes they prefer](semantics.md#partitions-and-delivery), and the calls on their way
  are made again: 34 of the 383 calls for streams.
- A tool loop leaves 2.8 MB on every node, where it left 8 MB. The model gets the whole transcript each
  round, but the journal keeps only what a request adds.
- 300 loops at once, with services and pauses ten times faster, all finished: 1,016 of them. 86 used
  to be ended for want of [room for their histories](limits.md). The nodes took up to 784 MiB, where
  they took 1.8 GiB.

### All kinds together

870 agents: 400 chat, 60 tool loops, 60 streams, 20 documents, 30 computing and 300 in a team.

| Kind | Commit | Answer | Beside its calls |
|---|---:|---:|---:|
| Chat | 1.7, 7.9 ms | 2.8, 14.4 s | 2 ms, 3.0 s |
| Tool loop | 1.9, 9.8 ms | 43, 75 s | 126 ms, 7.3 s |
| Stream | 1.8, 15 ms | 9.1, 42 s | 33 ms, 15 s |
| Document | 3.5, 6.5 ms | 0.8, 3.3 s | 44, 272 ms |
| Computing | 2.2, 9.0 ms | 321, 358 ms | |
| Team | 1.6, 3.5 ms | 8, 132 ms | |

- The seconds at p99 are again the calls made twice as partitions moved. In the second minute, when
  they had settled, the kernel added at most 4 ms to a chat and 38 ms to a stream.
- The nodes used 8–12% of the CPU and up to 268 MiB, and their workers another 142 MiB.
- `0f46b34` kept only four workers for these six tenants and started about 17 new ones a second on each
  node. The team then waited 320 ms and 19.2 s for its answers. Up to 64 workers now stay.
- **A noisy neighbour.** Beside 200 agents that never stop computing, a team of 50 waited 81 and 323 ms
  for its answers. Each of its steps goes next, but a running step isn't interrupted, and one of the
  neighbour's takes about 150 ms. When those took 15 ms, the team waited 17 and 40 ms.

### Faults

500 agents of the six kinds, with services and pauses ten times faster.

| Fault | Events | Longest commit | Stuck | Before |
|---|---:|---:|---:|---:|
| Leader killed for 30 s | 15,228 | 1.5 s | 0 | 0 |
| Leader frozen for 10 s | 13,374 | 2.1 s | 0 | 0, but 10 s to commit |
| Leader cut off for 30 s | 14,759 | 2.1 s | 0 | 0, but 10 s to commit |
| Model and tools gone for 2 s | 7,713 | 97 ms | 0 | 181 |
| 10 calls met a 500, a 429 or a dropped connection | 7,825 | 186 ms | 0 | 30 of 30 |
| 7 calls took 15 times as long | 7,726 | 79 ms | 0 | 17 of 17 |
| 4 replies over 8 MiB, 2 the agent couldn't read | 7,820 | 76 ms | 0 | 15 of 15 |

- A client leaves a node after [2 seconds of silence](semantics.md#network-and-retries), which is the
  2.1 s after a freeze or a cut. It used to wait 10.
- The replies over 8 MiB were the only calls to fail. Their agents were told and answered their users.
  The two agents that got junk crashed on it, and their state says that the event failed.
- **A node used to stop while a worker started.** It waited up to 10 s for each new process and did
  nothing else. With a worker program that takes 1.5 s to start, a small mix on the Mac finished 31
  events in 38 s, as nodes kept losing their partitions. Now it finishes 4,077, and the longest commit
  takes 1.2 s. This is the likely cause of two stalls of 4 to 10 s that we saw once each on a busy Mac
  and couldn't make happen again.

### Half an hour of everything

835 agents: the mix above with 15 tool loops and 10 documents, and 20 agents that crash, loop forever,
hoard memory or write too much state. Four calls in a thousand met a 500, a 429 or a dropped
connection. A node that led three partitions was killed at 5 minutes, frozen at 12 and cut off at 17,
and at 22 the model and tools went away for 2 s.

- Users checked 538,678 finished events. None was lost, repeated or skipped, and none was stuck. The
  only events to fail were 1,797 that the misbehaving agents spoiled themselves.
- Commits took 1.6–2.1 ms at p50. The longest took about 1.3 s after the kill and 2.1 s after the freeze
  and the cut. In the same mix over an hour, before, it was about 10 s after those two, and one agent was
  left waiting for good.
- In most minutes away from a fault, the kernel added 3 ms to a chat at p50 and 5 to 81 ms at p99. The
  longest waits, of up to 10 s, fit the four calls in a thousand that met an error.
- **Leaders spread out again.** After all three faults the nodes led three, three and two partitions.
  In the hour before, one ended with none while another made 84% of the calls.
- Two nodes ran it all again from their own logs: 1,080,013 steps each, and each step gave the same
  result. The third had caught up from snapshots after the kill, so its log has gaps.
- A node's memory rose to 498–547 MiB, as each partition filled its window of 100,000 requests and its
  store's cache. Over the hour it stopped rising after about 45 minutes, at 786 MiB.
- Each node kept 2.6–2.7 GiB of files and wrote 24 GiB to its drive. An hour used to take 7.5–7.9
  GiB and 70 GiB.
- **A flaw showed up.** When the frozen node went on, a leader's memory went from 368 to 1,023 MiB and
  stayed there for half a minute. The node answered every heartbeat that had come meanwhile, and for
  each answer the leader sent the same entries again: 48 copies in one turn, in a run on the Mac. Since
  `725da85` a node answers them once. In seven more minutes of this mix, with a freeze and a cut, no
  node went above 310 MiB. Users checked 124,692 events, and none was stuck.

## Three-machine procedure

Use the [Linux preflight and trial procedure](linux-checks.md) with **three named machines with separate
storage**. It uses mutual TLS, records the host and build, and checks acknowledged inputs after a
machine goes down. The [load harness](../tests/runtime/load.rs) times acknowledgements, and checks each
agent's sequence, count and last value through quorum reads.

- Record each machine's CPU, memory, OS, filesystem, drive and network, the build, where the clients ran
  and the seed.
- Run one and eight partitions with 1, 4, 16 and 64 clients. Publish every trial, including the ones that
  failed.
- Report the clients' p50 and p99 against the [targets](#commit-latency), and the total time through
  verification. If the time to drain grows, find out why before quoting a rate that can be sustained.
- Run the [server timing trial](linux-checks.md#memory-under-load) separately to see where delays are.
- Run the [simulator](../tests/runtime/simulation.rs) on each build with 100 seeds or more, with its
  temporary files on the drive under test:

  ```sh
  mkdir -p target/test-tmp
  TMPDIR="$PWD/target/test-tmp" COLOSSAL_SEEDS=100 cargo test --release --offline --locked
  ```

We ran it [on AWS](#three-machines-on-aws), and nobody has run it on bare metal.

## Three machines with the new kernel

The machines need separate drives and [a kernel that we support](linux-checks.md#supported-kernels). They have to
reach each other at port 7300, and a fourth one, from which the load comes, has to reach them at port 7400. It
also builds the programs, so all four need the same system. There, in a checkout with what
[building needs](../CONTRIBUTING.md#workflow):

```sh
cargo build --release --locked --workspace --bins
(cd engine && quickjs/build.sh && npm ci --ignore-scripts && node rig/strangers/fetch.js && node build.js)
mkdir -p target/next
cp target/release/{colossal-next,worker,gateway,door} engine/target/{engine.wasm,adapter.js} target/next
target/next/colossal-next init target/load --machines 10.0.0.1:7300,10.0.0.2:7300,10.0.0.3:7300
for machine in 1 2 3; do
  scp -rp target/next 10.0.0.${machine}:
  scp -rp target/load/$machine 10.0.0.${machine}:load
done
```

On each of the three, with the directory `load` on the drive under test:

```sh
next/colossal-next doctor load
next/colossal-next serve load
```

Then the load, with the key that `init` printed. First the clients send to all machines, and then only to the one that
leads, as those of 0.1.0 do. `status` says which one that is, here the first:

```sh
key=...
load() {
  COLOSSAL_LOAD_DOORS=$1 COLOSSAL_KEY=$key COLOSSAL_CA=target/load/1/ca.pem \
    cargo test --release --locked --test server how_long_messages_take
}
load https://10.0.0.1:7400,https://10.0.0.2:7400,https://10.0.0.3:7400
target/next/colossal-next status
load https://10.0.0.1:7400
```

- Each run makes a boundary of its own with 2,000 agents, and leaves it there. It takes about a minute, and says for
  1, 4, 16, 64 and 256 clients how long a message takes until it is accepted, how many a second are accepted and
  how many have their turns, and then the same until the reply.
- The agents run JavaScript, as a real cluster has no made-up engine. So compare them with the second table of
  [the runs on one Mac](#until-a-message-is-accepted), and remember that these go through the doors, with TLS.
- Each line names the machine that leads. If that changes within a run, or if it isn't the one that the clients
  send to, run it again.
- Record the machines, their drives and the network as [above](#three-machine-procedure), and run the load of 0.1.0 on the
  same ones.

We ran it [on AWS](#the-new-kernel-on-three-machines), with an engine that had been built on a Mac.
