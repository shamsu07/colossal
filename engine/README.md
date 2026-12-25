# The engine

JavaScript agents run in QuickJS, compiled to one WebAssembly module that is the same for everyone. The
[adapter](adapter) gives them what they expect of a browser or of Node. The [rig](rig) proves what the
[design](../docs/design/kernel.md#31-agents-turns-and-steps) rests on: a program can be thrown away at every
wait, and run again from its saved answers. It runs programs as a [worker](../crates/worker) does, but in its
own process.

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

## What the rig found

A turn runs three times: once its program stays in memory, once it is thrown away at every wait and run again
from the saved answers, and once it is shown a limit other than the one that was saved. Every request, effect,
result and log line has to be the same, and in the end the whole memory too. Answers come in a random order. One
answer in 12 takes a minute, providers refuse 1 request in 16, and agents cancel some calls and give up on others.

| Agent | Source | Lines changed | Turns | Events | Most calls open | Differences |
|---|---|---|---|---|---|---|
| Vercel AI SDK 7.1 | [ours](rig/agents/ai-sdk.js) | 0 | 2,000 | 100,459 | 34 | 0 |
| Anthropic SDK 1.25 | [ours](rig/agents/anthropic.js) | 0 | 2,000 | 100,338 | 34 | 0 |
| LangGraph.js 1.8 | [ours](rig/agents/langgraph.js) | 0 | 2,000 | 99,909 | 34 | 0 |
| OpenAI Agents SDK 0.25 | [ours](rig/agents/openai.js) | 0 | 2,000 | 100,009 | 33 | 0 |
| By hand, remembers what was left of its limits | [ours](rig/agents/budget.js) | 0 | 2,000 | 82,318 | 32 | 0 |
| Deep research, on AI SDK 4 and Firecrawl | [dzhng/deep-research](https://github.com/dzhng/deep-research), MIT | 0 | 2,000 | 46,069 | 20 | 0 |
| ResearchPilot, on AI SDK 6 and Firecrawl | [ajayerumeni/researchpilot](https://github.com/ajayerumeni/researchpilot), MIT | 0 | 300 | 41,683 | 6 | 0 |
| Research bot, on the OpenAI Agents SDK | [openai/openai-agents-js](https://github.com/openai/openai-agents-js), MIT | 0 | 2,000 | 20,000 | 20 | 0 |
| ReAct agent, on LangChain | [langchain-ai/react-agent-js](https://github.com/langchain-ai/react-agent-js), MIT | [2](rig/strangers/react-agent/changes.patch) | 2,000 | 23,328 | 1 | 0 |
| Flight booking, on the Anthropic SDK 0.91 | [TelivityAI/otaip](https://github.com/TelivityAI/otaip), Apache-2.0 | [6](rig/strangers/book-flight/changes.patch) | 2,000 | 64,716 | 1 | 0 |

Half of the turns had 2 calls open at once and half 20, where the agent allows it: ResearchPilot opens 6, and the
last two wait for each call. ResearchPilot takes about 140 events a turn, so it ran fewer. In 4 of its turns it
gave up, since planning hit its own time limit. The commits are in [sources.json](rig/strangers/sources.json).
Each stranger also has an `agent.js` and a `keys.js`, 8 to 17 lines together, in place of its own command line
and environment.

Nothing differed. A changed limit was noticed in the step in which the program looked at it. If it never looked,
nothing it did could depend on it. These turns ran on wasmtime 51, before the rig had the host of a worker. In
that one, on wasmtime 48, 200 turns of each agent (40 of the two that take the most memory) came to the same
outcomes.

The machine makes no difference either. 40 turns of each agent, with 2 and with 20 calls open, gave the same hash of
all their outcomes on a Mac (ARM) and on an AWS `m7i-flex.large` (x86-64, Linux 7.0).

| Framework | Where it may run |
|---|---|
| AI SDK 4, 6 and 7 | Inside |
| Anthropic SDK | Inside. Its tool runner keeps the conversation with the provider, and sends all of it again once that is gone |
| LangGraph.js, LangChain | Inside. A model named by a text, as in `"anthropic:..."`, has to be made with `new` instead |
| OpenAI Agents SDK | Inside. Its own sandboxes and MCP servers over stdio need an operating system, and its realtime voice a socket: those belong outside |

What it costs, on an Apple M5 Pro with wasmtime 48, which compiles the engine in 0.6 s. The last column was
measured with a turn on each of the 15 cores:

| Program | Its start | Made in | Begun in | A whole turn again |
|---|---|---|---|---|
| One line | 2.8 MiB | 18 ms | 0.2 ms | |
| By hand, with zod | 5.5 MiB | 40 ms | 0.4 ms | 7 to 8 ms, 41 events |
| Vercel AI SDK | 10.9 MiB | 66 ms | 0.8 ms | 66 to 74 ms, 50 events |
| Anthropic SDK | 12.9 MiB | 70 ms | 0.9 ms | 18 to 35 ms, 50 events |
| LangGraph.js | 26.0 MiB | 159 ms | 2 ms | 66 to 90 ms, 49 events |
| OpenAI Agents SDK | 29.1 MiB | 194 ms | 2 ms | 63 to 99 ms, 50 events |
| Deep research | 133 MiB | 612 ms | 12 ms | 57 to 136 ms, 15 to 37 events |
| ResearchPilot | 139 MiB | 620 ms | 12 ms | 218 to 300 ms, 116 to 155 events |

A start is made once for each deployment, and copied whenever a program begins, which is nearly all of that
column. Deep research and ResearchPilot load the tokenizer `js-tiktoken`, which takes 127 MiB by itself.
[A step in a worker](../docs/measurements.md#cost-of-a-worker) is measured apart.

## The interface

The host compiles `engine.wasm` once. A program is then nothing but memory.

1. **Split.** The host takes the data and the start function out of the engine's module, and makes a memory of
   that data. An engine that kept them would write over the memory of a saved start.
2. **Save a start.** In a copy of that memory it calls `_initialize`, then `load` with the adapter, then
   `load` with the program's text. The memory as it is then, byte for byte, is the start's file. No code
   is compiled for a program.
3. **Run.** Each turn gets a new memory, which is that file, mapped so that what the turn writes stays its
   own. The engine's code is joined to it. The host hands in one event at a time with `step` and gets back
   what the step came to.

| The engine exports | |
|---|---|
| `alloc(len) -> ptr` | Room for a text. `load` and `step` free it |
| `load(ptr, len)` | Runs a script. Only while a start is made |
| `step(ptr, len) -> ptr << 32 \| len` | Takes an event, and returns the outcome. It stays there until the next step |
| `memory`, `_initialize()` | |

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
| `{"cancel": {"tag"}}` | Only of an open call. An answer that still comes is ignored |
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
