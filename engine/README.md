# The engine

JavaScript agents run in QuickJS, compiled to one WebAssembly module that is the same for everyone. The
[adapter](adapter) gives them what they expect of a browser or of Node. The [rig](rig) proves what the
[design](../docs/design/kernel.md#31-agents-turns-and-steps) rests on: a program can be thrown away at every
wait, and run again from its saved answers.

```sh
quickjs/build.sh                        # target/engine.wasm, from pinned sources
npm ci --ignore-scripts                 # what the adapter and the rig's agents are bundled from
node rig/strangers/fetch.js             # agents that others wrote, for the rig
node build.js                           # target/adapter.js and the rig's agents
cd rig
cargo test --release                    # the adapter's tests, and what the rig has to notice
cargo run --release 1000 40 ai-sdk      # 1,000 turns of about 40 calls, with 2 and with 20 open
```

| Part | From | License |
|---|---|---|
| The engine | QuickJS-ng 0.19.0 with [one patch](quickjs/async-context.patch), and the C library of wasi-sdk 35 | MIT; Apache-2.0 with the LLVM exception, and MIT |
| URLs and copies in the adapter | core-js 3.52.0 | MIT |
| Streams in the adapter | web-streams-polyfill 4.5.1 | MIT |

The patch makes `AsyncLocalStorage` possible. JavaScript can't see what goes on in an `await`, so the engine
hands one value on from each job to the jobs that it causes.

## The interface

The host compiles `engine.wasm` once. A program is then nothing but memory.

1. **Split.** The host takes the data and the start function out of the engine's module, and makes a memory of
   that data. An engine that kept them would write over the memory of a saved start.
2. **Save a start.** In a copy of that memory it calls `_initialize`, then `load` with the adapter, then
   `load` with the program's text. It clears the stack, which is all below `__stack_pointer`, and wraps the
   memory in a module that has nothing else and exports it. No code is compiled for a program.
3. **Run.** Each turn gets a fresh instance of the start's memory, and the engine's code joined to it. The
   host hands in one event at a time with `step` and gets back what the step came to.

| The engine exports | |
|---|---|
| `alloc(len) -> ptr` | Room for a text. `load` and `step` free it |
| `load(ptr, len)` | Runs a script. Only while a start is made |
| `step(ptr, len) -> ptr << 32 \| len` | Takes an event, and returns the outcome. It stays there until the next step |
| `memory`, `__stack_pointer`, `_initialize()` | |

| The engine imports | |
|---|---|
| `env.memory` | |
| `rt.now() -> i64` | The step's time, in milliseconds since 1970. It stands still during a step |
| `rt.random(ptr, len)` | Random bytes from the step's seed |
| `rt.read(ptr, len, out, room) -> i32` | Reads named state as it was when the turn began, never the turn's own writes. Returns the length, or -1 if there is none, and writes only what fits in `room` |
| `rt.log(ptr, len)` | A line for the agent's author. Not an effect, and not saved |
| `rt.fail(ptr, len)` | The engine can't go on, and says why. Must not return |

All texts are UTF-8, and all but the scripts, logs and reasons are JSON.

**What is read** is `{"value": name}`, which gives the value, or `{"list": {"name", "from", "to"}}`, which
gives an array of the items.

**An event** is one of these. `left` comes with each: what is left of the agent's limits, as an object of
numbers.

| Event | |
|---|---|
| `{"left", "message": {"body", "values", "lists"}}` | Starts the turn. `values` holds the small named values, and `lists` the length of each list |
| `{"left", "answer": {"tag", "status", "headers", "body"}}` | The answer to a call. `headers` is an array of pairs, and `body` a text |
| `{"left", "answer": {"tag", "error"}}` | The call brought no answer |
| `{"left", "timer": {}}` | The time that the program asked for has come |

**An outcome** is `{"status": "open", "effects"}`, `{"status": "done", "result", "effects"}` or
`{"status": "failed", "reason", "effects"}`. If the program looked at what is left of its limits, the outcome
also has `"shown": {"left"}`, since the kernel can't work that out again. Effects are in the order in which the
program asked for them.

| Effect | |
|---|---|
| `{"call": {"tag", "method", "url", "headers", "body"}}` | The tags count the turn's calls from 1 |
| `{"cancel": {"tag"}}` | An answer that still comes is ignored |
| `{"timer": {"at"}}` | Wake the program at this time. There is one such time: a new one replaces the last, and null takes it back |
| `{"set": {"name", "value"}}`, `{"delete": {"name"}}` | |
| `{"append": {"name", "items"}}`, `{"cut": {"name", "count"}}` | |

To run a turn again, hand the saved events to a fresh program one by one, each with its saved time, seed and
`left`. Every outcome has to be the same text as before.

Nesting too deep ends in JavaScript's own `RangeError`, at the same depth everywhere, as long as the host
leaves WebAssembly 8 MiB of stack: twice what the deepest nesting takes that we know of. The thread needs more
than that, or a program can end the process. NaNs have to be canonical, and relaxed SIMD off.

What a program draws at random while its start is made is the same in every agent that begins from it.

## What programs don't get

- Files, processes and sockets. Node's modules for them can be imported, and name themselves when used.
- `Intl`. Dates and numbers come out in one format, whatever a program asks for.
- `import()` of a name that is made up while running. The bundler has to see it.
- Pieces of an answer as they arrive. A streamed answer comes whole.
