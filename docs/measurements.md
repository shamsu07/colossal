# Measurements

What an agent costs today, measured with the same counter written twice: in Rust
([agents/counter](../agents/counter)) and in Go ([agents/counter-go](../agents/counter-go)). For
each increment, a counter reads its count, makes one external call, and writes the sum. Go is the
first language with its own runtime we run; Python comes later (see the [roadmap](roadmap.md)).
The [last section](#three-nodes-under-load) puts a cluster of three nodes under load.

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

The load test runs a cluster of three `colossal node` processes, each with a replica of every
partition, on the machine above. They hold 1,000 agents of one tenant, and each agent keeps the
last event it was sent, in one step. Clients each send one event at a time, as YCSB's clients do,
to their share of the agents in turn, for five seconds, and time how long each event takes to
commit. Then they check that every event's step ran. The test runs once with one partition and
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
