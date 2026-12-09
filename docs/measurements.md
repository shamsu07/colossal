# Measurements

What an agent costs today, measured with the same counter written twice: in Rust
([agents/counter](../agents/counter)) and in Go ([agents/counter-go](../agents/counter-go)). For
each increment, a counter reads its count, makes one external call, and writes the sum. Go is the
first language with its own runtime we run; Python comes later (see the [roadmap](roadmap.md)).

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
| One invocation, end to end | 59–60 µs | 241–244 µs |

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
  step is a round trip to the tenant's worker process. The two syncs are shared by all 1,000
  agents. The worker is already running and has compiled the template.

Two more numbers don't depend on the language:

- **An idle agent**, one with nothing to run, takes 450–452 bytes. Measured over 100,000 agents.
  Each holds a pointer for the step it may have out, which costs 16 bytes of that.
- **The journal** takes 235 bytes for one invocation: 126 for the event and the first step, 109
  for the second step. Each is one log entry, which carries its Raft term.

## Against the design's estimates

| Gate | Design | Rust | Go |
|---|---|---|---|
| G1.1 fresh instance p99 | ≤ 10 µs | 10–11 µs, at the line | 119–128 µs, about 12× over |
| G1.6 overhead per resident agent | ≤ 150 KiB | 70 KiB | 1.5 MiB, about 10× over |
| G2.1 journal bytes per step | ≤ input + outputs + KV deltas + 256 B | 126 B against 272 B, and 109 B against 264 B | the same format |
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
4. **Idle agents are nearly free.** At about 450 bytes each, a million idle agents fit in under
   half a GiB.
5. **The journal stored each event twice** at first: once when it was queued, and again as the
   input of the step that handled it, so an event over about 145 bytes broke G2.1. Now the step
   that opens an invocation doesn't copy its event. The event stays in the agent's queue until the
   invocation ends, and replay reads it from there. A test holds a 10 KB event to G2.1.
6. **Isolation is cheap per step.** Running agents in a worker process instead of the node adds
   about 15 µs to an invocation here: a pipe round trip for each of its two steps. Starting a
   worker takes about 11 ms and compiling its templates as long as above, once per tenant. The
   first start of a freshly built worker takes about 0.4 s on macOS, which checks a new program
   when it first runs.
