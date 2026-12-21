# Measurements

For current results, see the [dedicated journal writer](#dedicated-journal-writer),
[journal batching and state reads](#journal-batching-and-state-reads) and
[large state recovery](#large-state-recovery).
The earlier cost study below used the same counter in [Rust](../agents/counter) and
[Go](../agents/counter-go). Each increment reads the count, makes one external call and
writes the sum. Those timings predate the shared journal and the current execution profile.

To run the measurement again (it needs Go 1.24 or later):

```sh
cargo test --release cost -- --ignored --nocapture
```

The code is in [src/worker/cost.rs](../src/worker/cost.rs).

## Machine

Apple M5 Pro, 15 cores, 24 GiB, macOS 27.2.1. Rust 1.98.1, Go 1.26.5, wasmtime 51 with Cranelift,
fuel metering on, wasmtime's default on-demand allocator. Workers run under macOS's sandbox. The
design assumes Linux, a pooling allocator and copy-on-write snapshots; none of those are in use
here.

Each timing is over 1,000 runs. The ranges show the spread across three runs of the whole
measurement.

## Results

| | Rust | Go |
|---|---|---|
| Wasm size | 27 KiB | 1,855 KiB |
| Compile, once per template and worker | 15–17 ms | 596–646 ms |
| Fresh instance, median / p99 | 4.9–5.1 µs / 9.9–11.3 µs | 88–90 µs / 119–128 µs |
| First step, median / p99 | 2.2 µs / 5.5–6.8 µs | 1.5–1.6 µs / 3.5–3.8 µs |
| Second step on a warm instance, median / p99 | 0.42 µs / 0.54–0.58 µs | 0.50 µs / 0.67–0.71 µs |
| Rebuild by replay, median / p99 | 8.0–8.6 µs / 13.9–16.8 µs | 92–93 µs / 124–139 µs |
| Linear memory of a waiting instance | 1,152 KiB | 2,368 KiB |
| Resident memory of a waiting instance | 70 KiB | 1,497 KiB |
| One invocation, end to end | 83–93 µs | 273–291 µs |

- **Fresh instance:** a new store and instance. For Go this includes `_initialize`, which starts
  the Go runtime.
- **First step:** the step that handles the event on a fresh instance. It reads the count and makes
  the call.
- **Second step:** the step that handles the call's result on the same instance. It writes the
  count. Workers keep no instances yet, so this is what keeping a waiting agent warm would save.
- **Rebuild by replay:** a fresh instance plus replaying the first step. A worker does this before
  every step that resumes an invocation.
- **Resident memory:** how much the process's resident memory grows with 1,000 waiting instances
  held, divided by 1,000.
- **End to end:** 1,000 agents each run one increment through the runtime: the event, the first
  step, a journal sync, the result, a rebuild by replay, the second step and another sync. Each
  step is a round trip to the tenant's worker process, and reads its agent's state from the
  partition's store first. The two syncs, and the store write that the second steps' counts go
  into, are shared by all 1,000 agents. The journal outgrows its snapshot twice on the way, so it
  compacts twice, archiving what it trims each time. The worker is already running and has
  compiled the template.

Two more numbers don't depend on the language:

- **An idle agent**, one with nothing to run, takes 377–378 bytes. Measured over 100,000 agents.
  Its state is in the store, so it takes no more memory than that, beyond what the store caches.
- **The journal** takes 236 bytes for one invocation: 127 for the event and the first step, 109
  for the second step. Each is one log entry, which carries its Raft term.

## Against the design's estimates

| Gate | Design | Rust | Go |
|---|---|---|---|
| G1.1 fresh instance p99 | ≤ 10 µs | 10–11 µs, at the line | 119–128 µs, about 12× over |
| G1.6 overhead per resident agent | ≤ 150 KiB | 70 KiB | 1.5 MiB, about 10× over |
| G2.1 journal bytes per step | ≤ input + outputs + KV deltas + 256 B | 127 B against 272 B, and 109 B against 264 B | the same format |
| G2.2 invocation start p99 | ≤ 1 ms with 64 KiB of state, decode included | 14–17 µs, plus a round trip to the worker | 124–139 µs, plus the round trip |

The counter's state is a few bytes, so G2.2 is only half tested: the 64 KiB case is still open.
G1.4 and G1.7 are about Python and wait for a Python agent.

## What this tells us

1. **Rust agents already fit the design's budgets**, on a laptop OS, without the pooling allocator
   or the snapshots the design counts on.
2. **Go's extra cost is start-up, not steps.** Go's steps cost about the same as Rust's. The extra
   85 µs and 1.4 MiB per instance come from instantiating a 1.9 MB module and starting the Go
   runtime, again for every fresh instance. The design's answer is to start instances from a
   snapshot taken after start-up and share its pages copy-on-write. Go needs that, and Python will
   need it more.
3. **Replay is cheap while invocations are short.** A resumed step costs one fresh instance plus
   the steps it replays.
4. **Idle agents are nearly free.** At under 400 bytes each, a million idle agents fit in under
   400 MiB, whatever state they hold.
5. **The journal stored each event twice** at first: once when it was queued, and again as the
   input of the step that handled it, so an event over about 145 bytes broke G2.1. Now the step
   that opens an invocation doesn't copy its event. The event stays in the agent's queue until the
   invocation ends, and replay reads it from there. A test holds a 10 KB event to G2.1.
6. **Isolation is cheap per step.** Running agents in a worker process instead of the node adds
   about 15 µs to an invocation here: a pipe round trip for each of its two steps. Starting a
   worker takes about 11 ms and compiling its templates as long as above, once for each worker. The
   first start of a freshly built worker takes about 0.4 s on macOS, which checks a new program
   when it first runs.
7. **State on disk costs about 7 µs an invocation.** With agents' state in memory, an invocation
   end to end took 68–70 µs in Rust and 241–247 µs in Go, measured beside the numbers above.
   Reading the state from the store before each step, and writing what the invocation wrote,
   adds 6–7 µs in Rust; Go's spread hides it. An idle agent no longer holds a map for its state,
   which saved 58 bytes even when the map was empty.
8. **Keeping the log's history costs about 8 µs an invocation here.** Compacting first appends
   what it trims to the archive and syncs it, and the 1,000 invocations measured compact twice.
   With the archive's syncs left out, an invocation end to end took 74–82 µs in Rust and
   250–263 µs in Go, beside the numbers above. On macOS, Rust syncs with `F_FULLFSYNC`, which
   flushes the drive's own cache. A journal cut into segments, as etcd's is, would trim by moving
   whole segments into the archive, with no copy and no sync of its own.

## Three nodes under load

These are historical results from per-partition journals. The command in this section
reproduces that workload on `ea1b801`. For the current test, use the procedure below.

The original test ran a cluster of three `colossal node` processes, each with a replica of every
partition, on the machine above. They hold 1,000 agents of one tenant, and each agent keeps the
last event it was sent, in one step. Clients each send one event at a time, as YCSB's clients do,
to their share of the agents in turn, for five seconds, and time how long each event takes to
commit. The original check compared the last value per agent. The test runs once with one partition and
once with eight.

```sh
cargo test --release load -- --ignored --nocapture
```

The code is in [tests/runtime/network.rs](../tests/runtime/network.rs). The ranges show the spread
across three runs.

| Clients | One partition: events/s | p50 / p99 | Eight partitions: events/s | p50 / p99 |
|---|---|---|---|---|
| 1 | 56–57 | 18.0 ms / 21–22 ms | 56–57 | 18.0 ms / 21–22 ms |
| 4 | 133–150 | 24–27 ms / 51–95 ms | 64–65 | 60–61 ms / 87–93 ms |
| 16 | 445–462 | 31–33 ms / 89–115 ms | 86–115 | 136–190 ms / 201–265 ms |
| 64 | 1,598–1,685 | 34–36 ms / 90–112 ms | 288–304 | 206–220 ms / 266–328 ms |

A sync here is `F_FULLFSYNC`, which Rust uses on macOS because it also flushes the drive's cache.
One takes 3.0 ms at the median and 4.1 ms at p99, and three processes syncing at once wait 8.8 ms
each: the drive flushes about 330 times a second, one flush at a time. A plain `fsync`, which
leaves the data in the drive's cache, takes 0.03 ms.

G3.2 asks for commits of at most 100 µs at p50 and 250 µs at p99 on bare metal, and 1.5 ms and
4 ms in the cloud, at light and at heavy load. Here they take 18 ms and 21–22 ms with one client,
and 34–36 ms and 90–112 ms with 64 clients on one partition.

### What the load test tells us

1. **A commit waits on the drive.** With one client, an event takes about six flushes: all three
   nodes sync the event, and then all three sync its step, on one drive that flushes one at a
   time. On three machines each node flushes its own drive, so a commit should wait for about one
   flush. G3.2's bare-metal bound assumes drives that keep their cache through a power cut, where
   a sync takes tens of microseconds.
2. **Clients share syncs.** A sync covers everything appended since the last one, so 64 clients
   on one partition commit about 30 times as many events as one client, each waiting only about
   twice as long.
3. **Partitions don't.** A node syncs each partition's journal on its own, one after another, so
   with 64 clients eight partitions commit under a fifth of what one partition does, and each
   commit waits six times as long. One write-ahead log for all of a node's partitions, as TiKV's
   raft-engine keeps, would take one sync for all of them.
4. **Reads wait behind syncs.** A node answers a read in about 40 µs when it is idle. Under load,
   a read waits for whatever the node's loop is syncing, which took up to about 50 ms.
5. **Clients need lasting connections.** The client used to open a connection for each request.
   A closed connection holds its port for 30 seconds on macOS, which has 16,384 ports for them, so
   at 1,600 requests a second the ports would run out in about ten seconds. The client now keeps a
   connection to each node.

## Shared journal and verified execution

On 12 December 2026, three local release-mode trials ran on one Mac, with three node
processes sharing the host, drive and loopback network. The tested revision is `f0a3f07` (tree `09c75e5`).
Each trial used new directories, 1,000 agents in one tenant and one Wasm module. Each of the
64 warm-up agents received one input before measurement. Clients issued one request at a
time for five seconds. All 24 batches passed, covering 66,597 timed inputs.

**At 64 clients the median input rate was 1,888/s with one partition and 1,346/s with eight.**
Median p99 acknowledgement latency was 60.15 ms and 139.49 ms respectively. At one
partition the verification phase took another 0.759–1.079 seconds after sending ended.
With eight partitions it took 0.093–0.096 seconds. These times include client reads and any
outstanding execution. The higher admission rate did not mean earlier completion.

The [harness](../tests/runtime/network.rs) gives each agent consecutive sequence numbers.
The guest increments a counter, remembers its last input and records a permanent error if
a sequence differs from the expected count. A quorum read checks each active agent after
each batch. The separate [regression test](../tests/runtime/network.rs) substitutes a duplicate
for a missing event. Counting alone would miss that error.

“Send” ends at the last acknowledgement of an input in the batch. “Verified” runs from
the same start through the final successful check. Percentiles use nearest ranks across
individual acknowledgements. The table gives all three trials in run order.

| Trial | Partitions | Clients | Inputs | Send (s) | Inputs/s | p50 (ms) | p99 (ms) | Verified (s) |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 1 | 1 | 301 | 5.014 | 60 | 16.13 | 22.70 | 5.057 |
| 1 | 1 | 4 | 735 | 5.015 | 147 | 26.94 | 55.21 | 5.101 |
| 1 | 1 | 16 | 2292 | 5.015 | 457 | 34.97 | 65.85 | 5.112 |
| 1 | 1 | 64 | 9170 | 5.036 | 1821 | 35.92 | 63.50 | 5.795 |
| 1 | 8 | 1 | 299 | 5.012 | 60 | 16.81 | 24.03 | 5.061 |
| 1 | 8 | 4 | 560 | 5.021 | 112 | 35.96 | 60.93 | 5.094 |
| 1 | 8 | 16 | 1852 | 5.023 | 369 | 40.70 | 103.31 | 5.127 |
| 1 | 8 | 64 | 6783 | 5.041 | 1346 | 41.01 | 163.46 | 5.134 |
| 2 | 1 | 1 | 304 | 5.005 | 61 | 15.99 | 24.85 | 5.054 |
| 2 | 1 | 4 | 704 | 5.024 | 140 | 27.24 | 50.06 | 5.103 |
| 2 | 1 | 16 | 2103 | 5.039 | 417 | 36.97 | 65.84 | 5.142 |
| 2 | 1 | 64 | 9570 | 5.061 | 1891 | 31.07 | 60.15 | 6.140 |
| 2 | 8 | 1 | 297 | 5.011 | 59 | 17.05 | 22.10 | 5.060 |
| 2 | 8 | 4 | 582 | 5.022 | 116 | 35.83 | 54.17 | 5.103 |
| 2 | 8 | 16 | 1880 | 5.091 | 369 | 40.03 | 107.13 | 5.189 |
| 2 | 8 | 64 | 6657 | 5.040 | 1321 | 41.77 | 139.49 | 5.136 |
| 3 | 1 | 1 | 294 | 5.018 | 59 | 17.90 | 25.98 | 5.064 |
| 3 | 1 | 4 | 753 | 5.007 | 150 | 26.11 | 47.81 | 5.088 |
| 3 | 1 | 16 | 2330 | 5.029 | 463 | 33.08 | 63.16 | 5.128 |
| 3 | 1 | 64 | 9500 | 5.031 | 1888 | 32.95 | 60.07 | 6.001 |
| 3 | 8 | 1 | 310 | 5.010 | 62 | 15.82 | 19.94 | 5.060 |
| 3 | 8 | 4 | 584 | 5.023 | 116 | 35.04 | 57.01 | 5.097 |
| 3 | 8 | 16 | 1869 | 5.081 | 368 | 39.28 | 108.27 | 5.178 |
| 3 | 8 | 64 | 6868 | 5.037 | 1363 | 41.10 | 127.01 | 5.133 |

This workload does more guest work than the historical test. It also uses quorum reads and
a different verification pass. The table cannot isolate the effect of the WAL change.
The numbers are for short, closed-loop bursts without external HTTP or model calls. They do
not establish sustained throughput, end-to-end workflow rates, production isolation or
the design's G3.2 latency targets.

Run the local workload from the repository root with the installed toolchain and dependencies.

```sh
mkdir -p target/load-tmp
export TMPDIR="$PWD/target/load-tmp"
cargo test --locked --offline --release --test runtime network::load -- --ignored --exact --nocapture
```

## Kernel validation

These release builds ran on one Mac with three processes sharing a disk and
loopback. The [test](../tests/runtime/network.rs) uses 1,000 agents, consecutive
events and a quorum read of every active agent. A client allows one outstanding
input. All rates below count acknowledgements. Verified time includes execution
and final reads. No external calls or inference run in this workload.

### Replication and compaction

In the baseline (`f1ebeaa`), the server waited for a local journal sync before
sending even the appends Raft had already released. In `7fb3ecb` the leader starts
replication over connected sockets before its own sync. Follower confirmations and
client receipts still wait for the appropriate durability barriers.

These runs started at 64 clients, on fresh directories, for five seconds. All
sequences verified. Median eight-partition throughput increased from 1,271 to 1,533
inputs/s. Median p99 moved from 193.66 to 173.85 ms. One trial reached 232.37 ms.
The single-partition runs admitted work faster than they completed it, with the
last verification now over six seconds from the start. This experiment does not
establish sustainable throughput.

| Server | Trial | Partitions | Inputs | Inputs/s | p50 ms | p99 ms | Verified s |
|---|---:|---:|---:|---:|---:|---:|---:|
| Baseline | 1 | 1 | 8777 | 1740 | 35.89 | 90.25 | 5.640 |
| Baseline | 1 | 8 | 6402 | 1271 | 42.04 | 165.25 | 5.120 |
| Baseline | 2 | 1 | 9331 | 1859 | 32.86 | 86.28 | 5.707 |
| Baseline | 2 | 8 | 6430 | 1275 | 42.18 | 193.66 | 5.140 |
| Baseline | 3 | 1 | 8716 | 1738 | 33.99 | 117.89 | 5.624 |
| Baseline | 3 | 8 | 6358 | 1261 | 42.06 | 200.11 | 5.132 |
| Overlap | 1 | 1 | 11031 | 2191 | 27.07 | 95.05 | 6.889 |
| Overlap | 1 | 8 | 8125 | 1609 | 32.22 | 158.14 | 5.147 |
| Overlap | 2 | 1 | 10570 | 2103 | 27.15 | 80.98 | 7.297 |
| Overlap | 2 | 8 | 6873 | 1366 | 36.30 | 232.37 | 5.161 |
| Overlap | 3 | 1 | 11850 | 2354 | 24.25 | 73.89 | 7.326 |
| Overlap | 3 | 8 | 7705 | 1533 | 33.04 | 173.85 | 5.164 |

A second experiment on `47dba15` used **one fresh eight-partition cluster per
row** and three consecutive five-second batches per cluster, at 64 clients.
Warm clients found their leaders by reading each assigned partition before timing.
The first batch still showed high tail latency. Each group also has to sync its
store and archive at compaction, even with a shared WAL. The two experimental
builds changed only the compaction floor. Each cell lists all three batches in order.

| Compaction floor and connections | Inputs/s | p99 ms |
|---|---|---|
| 64 KiB, cold | 1547 / 1866 / 1692 | 150.94 / 67.33 / 79.08 |
| 64 KiB, warm | 1635 / 1788 / 1966 | 154.03 / 76.22 / 61.25 |
| 64–512 KiB by group, cold | 1576 / 1570 / 1882 | 118.87 / 101.06 / 81.23 |
| 1 MiB, cold | 1914 / 2047 / 2039 | 119.19 / 45.03 / 47.05 |

`9a7f75f` raised the shared-journal floor to 1 MiB. It retains more log data
between compactions. The short experiment can move sync work past a measurement
window. It cannot isolate every source of tail latency. Do not extrapolate it to
independent devices or use it as evidence of G3.2.

### Commit and execution timing

Two changes shortened the path through the node loop. The server flushes receipts
as soon as the previous input is durable and applied on a quorum-confirmed leader.
It also lets already-running workers complete more steps in a single journal batch.
The runtime continues to hold uncommitted receipts and external effects.

The table compares `b7b2372` with `aaf05b7` on the same Mac. Each fresh cluster
ran three consecutive five-second batches at 64 clients with one tenant. We ran
two clusters per configuration, plus two more baseline clusters at eight partitions.
All sequences and values verified. **Verified inputs/s** divides total timed inputs
by total seconds from each batch start through its final successful quorum reads.
It includes execution and drain time. The latency columns are medians across the
batches' individual acknowledgement percentiles. The last column gives the worst
batch p99.

| Partitions | Build | Batches | Inputs | Verified seconds | Verified inputs/s | p50 ms | p99 ms | Worst p99 ms |
|---:|---|---:|---:|---:|---:|---:|---:|---:|
| 1 | Baseline | 6 | 60,626 | 39.743 | 1,526 | 32.92 | 66.01 | 80.38 |
| 1 | Updated | 6 | 76,885 | 33.905 | 2,268 | 26.84 | 44.99 | 67.10 |
| 8 | Baseline | 12 | 124,068 | 61.482 | 2,018 | 30.09 | 47.91 | 101.64 |
| 8 | Updated | 6 | 76,409 | 30.762 | 2,484 | 24.77 | 34.87 | 78.71 |

The rate through verification rose 49% with one partition and 23% with eight.
One partition still accumulated work during the timed window. Its slowest drain
took 885 ms. Eight partitions took at most 112 ms to drain and verify.
Tail latency remains above G3.2 on this host. These short, closed-loop tests do
not establish a sustainable arrival rate or measure real model or tool calls.

In separate local microbenchmarks, encoding a 4 KiB entry into the journal batch
fell from 259 ns to 102 ns per frame across 16 paired trials. Checking 1,024 pending
releases with no new commits fell from 232 ns to 2.8 ns across 12 paired trials.
Full queue drains were roughly flat. Both measurements exclude I/O. Before
the scheduling changes, median eight-partition acknowledgements stayed near
2,060/s. Flushing receipts earlier brought that median above 2,500/s, but one
partition then took up to 9.74 seconds through verification for a five-second
batch. Including ready steps in the same sync reduced that backlog.

Run each cluster on fresh local storage. Repeat with depth 3 for eight partitions.

```sh
mkdir -p target/test-tmp
TMPDIR="$PWD/target/test-tmp" COLOSSAL_LOAD_CLIENTS=64 COLOSSAL_LOAD_DEPTH=0 \
  COLOSSAL_LOAD_ROUNDS=3 COLOSSAL_LOAD_SECONDS=5 \
  cargo test --release --offline --locked --test runtime network::load -- --ignored --exact --nocapture
```

### Journal batching and state reads

A single counter input often took two journal syncs. The worker could finish
just after the leader sealed the input, putting the step in the next batch.
The server now makes one extra pipe poll when a fresh send is the only pending
receipt and its agent has the only running step. The poll requests at most
50 µs within the existing 500 µs scheduling window. The OS can wake the node
later. A slow step still runs separately. Grants, retries of failed workers,
cold starts and busy batches skip this poll. Receipt and effect release still
require commitment.

In separate five-second trials with journal timing enabled, the original
scheduler acknowledged 57 inputs/s while each replica reported roughly
110–118 syncs per second under load. The updated scheduler acknowledged
121 inputs/s at roughly 115–133 syncs per second. The samples span ten
ticks each and their boundaries differ from the client's timing window.

The journal packs small writes across groups into a buffer with a 64 KiB
target. Large frames stay intact. Compaction first appends any buffered
entries so the archive can read them, then syncs the archive before the
compaction frame reaches the journal. Each partition also shares one read
view across a wave of ready jobs and overlays each agent's pending writes.

We compared `4e732c5` and `fa8cc3f` in baseline, updated, updated, baseline
order. Each pass used fresh three-process clusters on one Mac with loopback,
one tenant, 1,000 registered agents, cold client connections and sampling off.
Each cluster ran three consecutive batches. A batch lasted three seconds
at one client and five seconds at 64. Every batch verified the sequences,
counts and last values for all touched agents. The rates below include
time through verification. The p50 and p99 columns are medians of six batch
percentiles. The last column is the highest batch p99.

| Clients | Partitions | Build | Inputs | Verified seconds | Verified inputs/s | p50 ms | p99 ms | Worst p99 ms |
|---:|---:|---|---:|---:|---:|---:|---:|---:|
| 1 | 1 | Baseline | 1,180 | 18.262 | 64.6 | 16.42 | 26.03 | 31.91 |
| 1 | 1 | Updated | 2,149 | 18.307 | 117.4 | 8.96 | 11.48 | 12.04 |
| 64 | 1 | Baseline | 73,435 | 31.397 | 2,339 | 27.04 | 42.40 | 98.84 |
| 64 | 1 | Updated | 75,450 | 31.127 | 2,424 | 27.00 | 54.32 | 78.48 |
| 64 | 8 | Baseline | 75,751 | 30.739 | 2,464 | 26.59 | 37.48 | 73.02 |
| 64 | 8 | Updated | 77,433 | 30.742 | 2,519 | 24.54 | 35.80 | 66.58 |

The single-client gain held across clusters. The two baseline clusters
verified 56 and 73 inputs/s. The updated clusters verified 119 and 116. At 64 clients,
the combined rates rose 3.6% and 2.2%. Those differences are small relative
to variation between runs. With one partition, median batch p99 rose 28% even
though the worst batch improved. The longest time after acknowledgements
was 461 ms, compared with 408 ms before. Eight partitions took at most
98 ms after acknowledgements, compared with 104 ms before.

We discarded two scheduling experiments. A short run with a worker
poll on busy batches saw higher p99. Processing ready sockets before
checking the others also reduced the one-partition rate in a short trial.

We repeated the 64-client, single-partition case with one 15-second batch
per fresh cluster in the same order. The updated harness also printed the
verified rate after the last quorum read. Baseline p99 was 53.20 and 40.92 ms.
Updated p99 was 45.76 and 49.94 ms. Baseline throughput was 2,521 verified
inputs/s (76,308 in 30.268 s). Updated throughput was 2,502 (75,945 in
30.354 s). These runs show no clear improvement at high load. G3.2 remains open.

A separate [state-read benchmark](../src/store.rs) ran 1,000 waves of
16 agents against a warm store of 1,000 agents, fetching one key per agent.
Opening one table view per wave reduced the median from 524.5 to 242 ns
per lookup across 16 paired trials after warm-up. This excludes worker
execution, replication and syncs.

```sh
mkdir -p target/test-tmp
TMPDIR="$PWD/target/test-tmp" cargo test --release --offline --locked --lib \
  store::tests::measure_wave_reads -- --exact --ignored --nocapture
```

Use the load command above with the listed client count and duration.
For a separate timing run, enable [journal samples](linux-checks.md#memory-under-load).

### Dedicated journal writer

The [TCP writer](storage.md#journal-writer) lets the event loop handle worker
answers and replication while the disk syncs. It keeps one batch in flight.
A faster disk can still shorten a single request's wait. Moving the wait to a
different thread helps most when other work is ready.

We compared `474581d` with `a04f054` in baseline, writer, writer, baseline order.
The [same counter workload](#journal-batching-and-state-reads) used three local
processes on one Mac, one tenant, 1,000 agents and cold client connections.
Each pass used fresh storage per configuration and three consecutive timed
batches of three seconds at one client or five seconds at 64. Sampling was off.
All 36 batches verified. Rates divide total inputs by total time through the
last quorum reads. Latency columns show the medians of the six batch
acknowledgement percentiles, followed by the highest batch p99.

| Clients | Partitions | Build | Inputs | Verified seconds | Verified inputs/s | p50 ms | p99 ms | Worst p99 ms |
|---:|---:|---|---:|---:|---:|---:|---:|---:|
| 1 | 1 | Baseline | 2,257 | 18.323 | 123.2 | 8.890 | 11.165 | 11.88 |
| 1 | 1 | Writer | 2,331 | 18.308 | 127.3 | 7.985 | 11.175 | 12.67 |
| 64 | 1 | Baseline | 74,634 | 32.670 | 2,284.5 | 26.915 | 47.165 | 74.43 |
| 64 | 1 | Writer | 111,779 | 30.642 | 3,647.9 | 17.765 | 29.855 | 40.89 |
| 64 | 8 | Baseline | 76,806 | 30.760 | 2,496.9 | 24.485 | 35.375 | 60.33 |
| 64 | 8 | Writer | 102,067 | 30.698 | 3,324.9 | 18.020 | 38.825 | 64.78 |

With 64 clients, verified throughput rose 59.7% on one partition and 33.2%
on eight. The longest interval after acknowledgements on one partition fell
from 622 to 96 ms. On eight partitions, median batch p99 **rose** by 3.45 ms.
At one client the 3.4% change was small relative to run-to-run variation.
The earlier single-client gain came from sharing the input and step sync.

We repeated both 64-client configurations with one 15-second batch per
cluster, using the same order. The writer build was `6fe5b85`, which also
defers new gateway calls for a group while its checkpoint is in flight.
Both runs per build and partition count passed verification.

| Partitions | Build | Inputs | Verified seconds | Verified inputs/s | Batch p99 ms | Time after acknowledgements ms |
|---:|---|---:|---:|---:|---|---|
| 1 | Baseline | 92,935 | 34.662 | 2,681.2 | 38.44, 42.69 | 3,698, 952 |
| 1 | Writer | 108,990 | 30.214 | 3,607.3 | 33.67, 35.04 | 96, 91 |
| 8 | Baseline | 75,654 | 30.262 | 2,500.0 | 37.68, 36.05 | 101, 102 |
| 8 | Writer | 98,514 | 30.226 | 3,259.2 | 53.24, 51.35 | 85, 102 |

The longer runs gained 34.5% and 30.4% respectively. Both eight-partition
writer runs had worse p99 than either baseline run. The closed-loop clients
also offered more work as replies sped up. These trials cannot isolate the
cause of the regression or predict independent disks. The cloud target is
1.5 ms p50 and 4 ms p99 at both light and heavy load. The local client
acknowledgements are well above those numbers. G3.2 remains open.

To reproduce a single configuration, use a fresh cluster at each revision.
Set depth to 0 or 3. For short batches set rounds to 3 and seconds to 3 at
one client or 5 at 64 clients.

```sh
mkdir -p target/test-tmp
TMPDIR="$PWD/target/test-tmp" COLOSSAL_LOAD_CLIENTS=64 COLOSSAL_LOAD_DEPTH=3 \
  COLOSSAL_LOAD_ROUNDS=1 COLOSSAL_LOAD_SECONDS=15 \
  cargo test --release --offline --locked --test runtime network::load -- --ignored --exact --nocapture
```

#### Progress during sync

In a separate five-second trial of `7070c33` with 64 clients and one partition,
we enabled [journal and receipt timing](linux-checks.md#memory-under-load).
The leader returned to the event loop 2,733 times while a batch was still in
flight. Among the 16,761 committed receipts in its reports, four took at most
4 ms and none took at most 1.5 ms. These server timings run from receipt
registration to collection after commit. The reporting windows include
warm-up and omit the last partial window. The client verified 17,532 timed
inputs over 5.114 seconds with p50 17.94 ms and p99 36.95 ms.

The longest submission-to-completion interval observed by the loop was
486 ms during warm-up. The longest journal sync reported in that window
was 8.3 ms. The former includes scheduling and event-loop delay. During the
last four full reporting windows, the longest observed writer interval was
28.1 ms. More throughput does not establish low commit latency.

We also ran one 25-second, 64-client, eight-partition trial per build
with journal sampling enabled. The baseline (`474581d`) verified 62,449
inputs in 25.136 s at 2,484.5/s. The writer (`7070c33`) verified 84,466
in 25.134 s at 3,360.6/s. Each node reported eight compactions in both
runs. Client p99 fell from 56.45 to 37.37 ms in this pair, reversing the
direction in the shorter uninstrumented trials. Keep these results separate.

Across all three writer nodes, 12 reporting windows included compaction
and 67 had syncs without compaction. The median of each window's longest
submission-to-completion interval was 51.8 ms with compaction and 12.8 ms
without. That association warrants measuring store and archive time separately.
It cannot establish what caused an individual request to wait. Only seven
of 83,622 reported committed receipts finished within 4 ms.

#### Restart and catch-up

The debug and release suites on `7070c33` each passed 192 tests. The release
suite ran 100 simulation seeds. The [writer tests](../src/node/server/persistence_tests.rs)
hold sync open while both followers acknowledge, exercise 25 leader ticks,
inject a sync error and check recovery after shutdown. The
[Raft tests](../src/replica/persistence_tests.rs) separately delay completion
across votes, conflicting appends, compactions and snapshots.

A separate two-tenant run killed and restarted all three processes immediately
after the five-second send phase. It verified 17,226 timed inputs on one
partition and 16,348 on eight. A mutual TLS restart test on eight partitions
verified 16,518 inputs including warm-up. A 272 MiB snapshot test required
the recovered peer for a fresh write, then checked the data after restart.
These exercises used one host and did not simulate loss of device power.

### Large state recovery

The [large-state test](../tests/runtime/network.rs) writes a different 1 MiB
value for each agent while one voter is down. After compaction it stops the
healthy follower and requires a new write with the lagging voter. It then kills
all processes, restarts only the two followers and checks that the recovered
voter leads and returns every byte. The final test also checks that this
workload leaves the follower's live journal below 2 MiB.

These are one-host release trials with the same workload on `b7b2372` and
`7fa8690`. The test harness landed separately in `5944676`. Each row is one run
per build. Times include reconnection and a fresh committed write. RSS is
the largest sample for each node process during
that phase, polled with `ps` and a 20 ms sleep. Short peaks can be missed.
The samples exclude worker processes and filesystem cache.

| Stored values | Previous catch-up | Streamed catch-up | Previous leader / follower KiB | Streamed leader / follower KiB |
|---:|---:|---:|---:|---:|
| 64 MiB | 0.406 s | 0.309 s | 110,224 / 341,136 | 44,512 / 16,960 |
| 128 MiB | 0.699 s | 1.283 s | 166,752 / 669,840 | 53,200 / 17,184 |
| 240 MiB | 1.791 s | 1.251 s | 535,328 / 1,244,320 | 45,376 / 17,264 |
| 272 MiB | Rejected | 1.348 s | Interrupted | 55,008 / 16,976 |

The previous build repeatedly rejected 272 MiB and the trial was interrupted.
At 240 MiB the follower's sampled RSS fell by 98.6%. The 128 MiB run took
longer with streaming. These samples support the memory reduction, with too
few repetitions to estimate latency percentiles. The [remaining limits](limits.md)
include Raft metadata, per-agent state and staging space on disk.

A separate 1,024 MiB run on `aaf05b7` passed while other tests ran on the same
machine. The recovered voter served all 1,024 values after restart. Its live
journal remained below 2 MiB before restart. Sampled RSS during catch-up peaked
at 56,800 KiB on the leader and 17,792 KiB on the follower. This was a capacity
check with concurrent disk activity, so it is excluded from the timing table.

Run on a machine with several GiB free. Set `COLOSSAL_SNAPSHOT_MIB` to a value
from 1 to 1,024 to change the default 272 MiB.

```sh
mkdir -p target/test-tmp
TMPDIR="$PWD/target/test-tmp" cargo test --release --offline --locked --test runtime \
  network::large_state_snapshot -- --ignored --exact --nocapture
```

### Faults and recovery

- The release simulation completed seeds 0–99 with 1,500 fault ticks per seed,
  40 KiB messages and a 3,000-tick recovery deadline. It checked agreement,
  execution counts and replay up to any history gap. All 100 seeds passed on
  `9a7f75f`, `13ab89b`, `aaf05b7` and `eedba32`. The simulator uses embedded replication.
  Separate TCP tests cover disk-backed snapshot transfer and recovery.
- On `eedba32`, two mixed-tenant runs with 64 clients killed all three
  processes after the last acknowledgement and before verification.
  After restart, sequence, count and last-value checks passed for 15,458
  timed inputs at one partition and 12,822 at eight. Both runs shared the
  machine with the simulator and had queue and journal sampling enabled.
  A separate authenticated restart verified 391 inputs including warm-up.
  The 272 MiB test also passed after the journal batching change.
- The authenticated restart drill in `04c08b0` ran two tenants and eight partitions
  for 60 seconds with 64 clients. It acknowledged 85,124 timed inputs in 60.037 s
  (1,418/s, p50 43.49 ms, p99 86.03 ms) and verified by 60.155 s. After stopping all
  three processes abruptly and restarting them, the external count file matched
  all 85,188 inputs including warm-up.
- The plaintext loopback drill at `576e027` stopped all processes immediately after
  the final acknowledgement, before verification. With two tenants and 64 clients,
  one partition acknowledged 27,413 inputs in 15.006 s and verified by 24.261 s.
  Eight partitions acknowledged 19,955 in 15.038 s and verified by 17.117 s.
  Both runs passed, including the count, order and last value checks.
- The three-voter [restore test](../tests/runtime/network.rs) first failed
  because a crashed redb store could not open read-only. In `203ee1b` it
  recovered a disposable copy, checked the binding and compared the bytes
  of both stores and the journal for each voter. Only the restored set
  restarted. It retained its grant, rejected a conflicting request ID,
  accepted the original retry and delivered new mail across partitions.
  A separate copy with swapped stores failed before publication.
- The queue sampling smoke test on `a5b7ea7` used the debug build with 16
  clients, two tenants and eight partitions for five seconds. It produced
  216 parseable samples covering all 24 replicas in one shared log and
  verified all 2,572 inputs including warm-up after restart. This checks the
  sampling path. Peak resident memory under saturation remains unmeasured.

The 60-second and 15-second drills shared the Mac with the running simulation. Use them as failure
tests. Process termination leaves the OS and its disk cache running. Machine failure,
loss of a disk and Linux isolation still require separate evidence.

```sh
mkdir -p target/test-tmp
export TMPDIR="$PWD/target/test-tmp" COLOSSAL_LOAD_CLIENTS=64
COLOSSAL_LOAD_SECONDS=60 cargo test --release --locked --offline --test runtime \
  network::authenticated_restart -- --ignored --exact --nocapture
COLOSSAL_LOAD_TENANTS=2 COLOSSAL_LOAD_SECONDS=15 COLOSSAL_LOAD_RESTART=1 \
  cargo test --release --locked --offline --test runtime network::load -- --ignored --exact --nocapture
unset COLOSSAL_LOAD_CLIENTS
```

The final legacy check used a real `ea1b801` compacted single-voter directory.
An earlier run reproduced the step but could not prove the journal tail after
import. The importer now persists the elected voter's commit evidence before
publishing. Migration, backup and restoration then produced identical journal
and store bytes between the migrated and restored copies. The CLI replayed
one step across four entries with zero divergences and a confirmed tail.

### Earlier local matrix

On 13 December 2026, `e6b9d55` completed three release-mode trials using the
[local command above](#shared-journal-and-verified-execution). Each trial used
fresh storage at each depth, one tenant, plaintext loopback, 64 warm-up inputs and
the four client counts in order. The 24 batches verified all 98,272 timed inputs.
The simulation and other load tests had finished before these trials began.

At 64 clients, median p99 was **53.39 ms with one partition and 76.34 ms with
eight**. Both are far above the design's G3.2 cloud target of 4 ms and bare-metal
target of 250 µs. One partition admitted more inputs per second at the median
(2,846 vs 2,244), but took an additional 2.252 s through verification compared with
0.091 s for eight. Dividing each batch's inputs by total time through verification
gives median rates of 1,956/s and 2,204/s. These include the verification reads.
An acknowledgement alone would hide the larger execution backlog.

| Trial | Partitions | Clients | Inputs | Send s | Inputs/s | p50 ms | p99 ms | Verified s |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 1 | 1 | 367 | 5.000 | 73 | 13.62 | 23.21 | 5.046 |
| 1 | 1 | 4 | 1174 | 5.022 | 234 | 16.89 | 34.58 | 5.118 |
| 1 | 1 | 16 | 4088 | 5.059 | 808 | 18.09 | 42.32 | 5.147 |
| 1 | 1 | 64 | 14607 | 5.001 | 2921 | 21.02 | 53.39 | 7.253 |
| 1 | 8 | 1 | 383 | 5.015 | 76 | 13.08 | 22.37 | 5.065 |
| 1 | 8 | 4 | 696 | 5.023 | 139 | 28.86 | 49.09 | 5.097 |
| 1 | 8 | 16 | 2547 | 5.029 | 506 | 30.70 | 58.16 | 5.119 |
| 1 | 8 | 64 | 9812 | 5.030 | 1951 | 31.20 | 81.80 | 5.121 |
| 2 | 1 | 1 | 339 | 5.013 | 68 | 14.79 | 27.09 | 5.052 |
| 2 | 1 | 4 | 1000 | 5.014 | 199 | 20.10 | 35.15 | 5.112 |
| 2 | 1 | 16 | 3669 | 5.003 | 733 | 21.61 | 35.98 | 5.095 |
| 2 | 1 | 64 | 9608 | 5.012 | 1917 | 33.08 | 74.85 | 6.682 |
| 2 | 8 | 1 | 371 | 5.007 | 74 | 13.50 | 22.76 | 5.060 |
| 2 | 8 | 4 | 695 | 5.028 | 138 | 28.00 | 47.21 | 5.101 |
| 2 | 8 | 16 | 3033 | 5.014 | 605 | 25.23 | 50.93 | 5.110 |
| 2 | 8 | 64 | 11492 | 5.030 | 2285 | 27.08 | 76.34 | 5.121 |
| 3 | 1 | 1 | 359 | 5.004 | 72 | 13.93 | 22.83 | 5.047 |
| 3 | 1 | 4 | 1038 | 5.003 | 207 | 19.12 | 34.89 | 5.086 |
| 3 | 1 | 16 | 3577 | 5.010 | 714 | 22.14 | 39.09 | 5.108 |
| 3 | 1 | 64 | 14241 | 5.004 | 2846 | 21.01 | 41.73 | 7.282 |
| 3 | 8 | 1 | 294 | 5.023 | 59 | 17.98 | 26.86 | 5.062 |
| 3 | 8 | 4 | 851 | 5.019 | 170 | 22.95 | 45.32 | 5.093 |
| 3 | 8 | 16 | 2746 | 5.016 | 547 | 28.86 | 52.54 | 5.105 |
| 3 | 8 | 64 | 11285 | 5.030 | 2244 | 27.12 | 74.76 | 5.121 |

### Three-machine procedure

Use the [Linux preflight and trial procedure](linux-checks.md) with three named
machines and independent disks. It uses mutual TLS, records host and build details,
and checks acknowledged input after a machine outage. Publish the hardware, client
placement and all trials, including failures. This gate remains open.
