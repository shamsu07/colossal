# Measurements

For the current kernel, see [shared journal and verified execution](#shared-journal-and-verified-execution).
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

### Three-machine procedure

The fixture export and explicit-address mode passed a separate smoke test with three
loopback processes. The independent-machine gate remains open.

Use three **dedicated, trusted test hosts** with the same build and
separate storage. The load client writes to agent IDs 1 through 1,000. Use fresh test
directories for each trial and depth. Keep the ports private. The transport is unauthenticated.

1. On the client, prefix the local test command with `COLOSSAL_LOAD_EXPORT=1` to write
   `target/load.wasm`. Copy the identical fixture to each node. Build both binaries with
   `cargo build --release --locked` on each host.
2. Run the following in Bash on each host. Set `NODE_ID` to 1, 2 or 3 and `DEPTH` to 0
   or 3 on all hosts for that run. Replace the example IP addresses with the actual
   addresses, in node ID order. Set `DATA_DIR` to a fresh directory.

```bash
nodes='1=192.0.2.1:9000,2=192.0.2.2:9000,3=192.0.2.3:9000'
agents=()
for id in {1..1000}; do
  agents+=("$id:1:target/load.wasm")
done
target/release/colossal node "$DATA_DIR" "$NODE_ID" "$DEPTH" "$nodes" "${agents[@]}"
```

3. On the client, set the matching depth and addresses. Run the command once per fresh
   cluster. The client uses the supplied addresses instead of launching local nodes.

```sh
COLOSSAL_LOAD_NODES='192.0.2.1:9000,192.0.2.2:9000,192.0.2.3:9000' \
COLOSSAL_LOAD_DEPTH="$DEPTH" \
cargo test --locked --offline --release --test runtime network::load -- --ignored --exact --nocapture
```

4. Repeat each depth three times. Publish hardware, build revision, placement and raw
   results for every run. Treat any sequence mismatch, timeout or missed acknowledgement
   as a failed run.
