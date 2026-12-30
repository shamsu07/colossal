# The engine

JavaScript agents run in QuickJS, compiled to one WebAssembly module that is the same for everyone. The
[adapter](adapter) gives them what they expect of a browser or of Node. The [rig](rig) proves what the
[design](../docs/design/kernel.md#31-agents-turns-and-steps) rests on: a program can be thrown away at every
wait, and run again from its saved answers. It runs programs as a [worker](../crates/worker) does, but in its
own process, and then in the kernel with real workers.

```sh
(cd ../sdk && npm ci --ignore-scripts)  # what bundles agents
quickjs/build.sh                        # target/engine.wasm, from pinned sources
npm ci --ignore-scripts                 # what the adapter and the rig's agents are bundled from
node rig/strangers/fetch.js             # agents that others wrote, for the rig
node build.js                           # target/adapter.js and the rig's agents, bundled as sdk/ does it
cd rig
cargo test --release                    # the adapter's tests, and what the rig has to notice
cargo run --release 1000 40 ai-sdk      # 1,000 turns of about 40 calls, with 2 and with 20 open
cargo run --release kernel 4 10 ai-sdk  # 4 turns at once in the kernel, whose workers are killed
cargo run --release cost ai-sdk         # how long a step takes there
```

| Part | From | License |
|---|---|---|
| The engine | QuickJS-ng 0.19.0 with [one patch](quickjs/async-context.patch), and the C library of wasi-sdk 35 | MIT; Apache-2.0 with the LLVM exception, and MIT |
| URLs and copies in the adapter | core-js 3.52.0 | MIT |
| Streams in the adapter | web-streams-polyfill 4.5.1 | MIT |

The builds put the notices of their authors into `target/licenses`, from where they get into the npm package. The
archive of wasi-sdk has none, so those of its C library are in [`licenses`](licenses), as they are in
[wasi-libc](https://github.com/WebAssembly/wasi-libc/tree/1b72a152edb329d7b8400d03d5db85ede3dd13ac) and in
[LLVM's compiler-rt](https://github.com/llvm/llvm-project/tree/5b10d2d74929eae78912771222c9855af97496f4/compiler-rt),
the commits that wasi-sdk 35 is built from. Look at them again when its version changes.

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
| [Our library](../sdk/README.md), on the AI SDK 7.1 | [ours](rig/agents/library.js) | 0 | 600 | 31,574 | 33 | 0 |
| By hand, remembers what was left of its limits | [ours](rig/agents/budget.js) | 0 | 2,000 | 82,318 | 32 | 0 |
| Deep research, on AI SDK 4 and Firecrawl | [dzhng/deep-research](https://github.com/dzhng/deep-research), MIT | 0 | 2,000 | 46,069 | 20 | 0 |
| ResearchPilot, on AI SDK 6 and Firecrawl | [ajayerumeni/researchpilot](https://github.com/ajayerumeni/researchpilot), MIT | 0 | 300 | 41,683 | 6 | 0 |
| Research bot, on the OpenAI Agents SDK | [openai/openai-agents-js](https://github.com/openai/openai-agents-js), MIT | 0 | 2,000 | 20,000 | 20 | 0 |
| ReAct agent, on LangChain | [langchain-ai/react-agent-js](https://github.com/langchain-ai/react-agent-js), MIT | [2](rig/strangers/react-agent/changes.patch) | 2,000 | 23,328 | 1 | 0 |
| Flight booking, on the Anthropic SDK 0.91 | [TelivityAI/otaip](https://github.com/TelivityAI/otaip), Apache-2.0 | [6](rig/strangers/book-flight/changes.patch) | 2,000 | 64,716 | 1 | 0 |

Half of the turns had 2 calls open at once and half 20, where the agent allows it: ResearchPilot opens 6, and the
last two wait for each call. ResearchPilot takes about 140 events a turn, so it ran fewer. In 4 of its turns it
gave up, since planning hit its own time limit. The library came later, and ran only on the Mac, in the host of a
worker. The commits are in [sources.json](rig/strangers/sources.json). Each stranger also has an `agent.js` and a
`keys.js`, 8 to 17 lines together, in place of its own command line and environment.

Nothing differed. A changed limit was noticed in the step in which the program looked at it. If it never looked,
nothing it did could depend on it. These turns ran on wasmtime 51, before the rig had the host of a worker. In
that one, on wasmtime 48, 200 turns of each agent (40 of the two that take the most memory) came to the same
outcomes.

In the kernel it is the same. There the rules of the core, `crates/steps` and locked workers run the agents, and
every step begins from the program's start again. Turns of each agent ran twice, all at once. The second time all
workers were killed in about every third round, while they ran or waited, and every step, result, log line and call was
the same. One answer in 16 got lost on its way. The tools were such that a call goes out once at most, and none
went out twice.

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

| Program | Its start | Made in | A whole turn again |
|---|---|---|---|
| One line | 2.8 MiB | 18 ms | |
| By hand, with zod | 5.5 MiB | 40 ms | 7 to 8 ms, 41 events |
| Vercel AI SDK | 10.9 MiB | 66 ms | 66 to 74 ms, 50 events |
| Anthropic SDK | 12.9 MiB | 70 ms | 18 to 35 ms, 50 events |
| LangGraph.js | 26.0 MiB | 159 ms | 66 to 90 ms, 49 events |
| OpenAI Agents SDK | 29.1 MiB | 194 ms | 63 to 99 ms, 50 events |
| Deep research | 133 MiB | 612 ms | 57 to 136 ms, 15 to 37 events |
| ResearchPilot | 139 MiB | 620 ms | 218 to 300 ms, 116 to 155 events |

A start is made once for each deployment. A program then begins in 0.02 to 0.15 ms, since the start's file is its
memory, and only the pages that it writes to are copied. Deep research and ResearchPilot load the tokenizer
`js-tiktoken`, which takes 127 MiB by itself.
[A step in a worker](../docs/measurements.md#cost-of-a-worker) is measured apart.

## The interface

The host compiles `engine.wasm` once. A program is then nothing but memory.

1. **Split.** The host takes the data and the start function out of the engine's module, and makes a memory of
   that data. An engine that kept them would write over the memory of a saved start.
2. **Save a start.** In a copy of that memory it calls `_initialize`, then `load` with the adapter, then
   `load` with the program's text. Errors call them `adapter.js` and `agent.js`. The memory as it is then,
   byte for byte, is the start's file. No code is compiled for a program.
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

**What is read** is `{"value": name}`, which gives the value, `{"length": name}`, which gives how many items a
list has, or `{"list": {"name", "from", "to"}}`, which gives an array of the items.

Times are in milliseconds since 1970, and money in billionths of a dollar. An agent is named by its id, 32 hex
digits. A body that is JSON stands in a text as it is, and any other as a string.

### Events

An event is an object with one of the kinds below, and `left`: what is left of the agent's limits as
`{"money", "bytes", "time"}`. `money` is missing where there is no limit, and `time` is how many microseconds of a
processor the turn may still run.

| Event | |
|---|---|
| `{"message": {"from", "body"}}` | `from` is `{"caller"}`, someone outside, always with the same text, or `{"agent"}`. If this agent made that one, `from` has `helper` too, the name that it gave |
| `{"message": {"from", "failed"}}` | A helper failed in the turn with this number |
| `{"returned": {"to"}}` | A message came back, since nobody is there. `to` is as it was in `send` |
| `{"call": {"tag", "status", "headers", "body"}}` | The answer to a call. `headers` is an array of pairs, and `body` a text. If it is none, `bytes` has it in base64 instead |
| `{"ask": {"tag", "body"}}` | What a person said |
| `{"receive": {"tag", "from", "body"}}` | The message that the turn waited for, or one with `failed` |
| `{"timer": {"tag"}}` | It is time |

A call, a question and a wait for a message can also end with `{"tag", "error", "code"}`. `error` says in words
what happened, for the agent's author, and `code` is for programs:

| `code` | |
|---|---|
| `failed` | It didn't happen |
| `unknown` | It went out, and nobody knows what became of it. To repeat it may do the thing twice |
| `timedOut` | Nothing came before the deadline |
| `noMoney` | It could have cost more than is left |
| `refused` | No tool of the agent allows it. `error` says why |
| `tooLarge` | The answer is larger than its room |
| `unreadable` | An answer came that can't be told |

**A turn begins with one event,** whatever else is waiting, and that event also has `turn`. A step after it may
take several events. A turn begins with a message, a message that came back, or the end of a wait that an earlier
turn began.

| `turn` has | |
|---|---|
| `number`, `agent`, `version` | The turn's number, the agent's id, and the number of the program's text |
| `values`, `lists` | The small named values, and the length of each list |
| `complete` | Whether these are all. If not, the others have to be read |
| `waits` | What earlier turns still wait for, as in `[{"call": "model"}]`. Ends that are on their way already aren't in it |

### Outcomes

An outcome is `{"status": "open", "effects"}`, `{"status": "done", "result", "effects"}` or
`{"status": "failed", "reason", "effects"}`. If the program looked at what is left of its limits, the outcome
also has `"shown": {"left"}`, since the kernel can't work that out again. Effects are in the order in which the
program asked for them. A turn that fails does none of the effects of its last step.

| Effect | |
|---|---|
| `{"call": {"tag", "method", "url", "headers", "body"}}` | A request, with `bytes` in base64 instead of a `body` that is no text. It may also have `sending`, `room` and `deadline` |
| `{"ask": {"tag", "question", "room", "deadline"}}` | Asks a person. `room` is how many bytes they may say |
| `{"receive": {"tag", "deadline"}}` | Takes the agent's next message into the turn. One at a time |
| `{"timer": {"tag", "at"}}` | |
| `{"cancel": {"call": tag}}` | Or `ask`, `receive` or `timer`. An end that still comes is ignored |
| `{"send": {"to", "message"}}` | `to` is an agent's id, or the name of a helper of its own |
| `{"make": {"name", "message", "program", "within"}}` | Makes a helper, whose first message this is. `program` is a program's name. Without it, the helper runs what its maker runs, and without `within` it lives in its maker's boundary |
| `{"end": {"name"}}` | Ends a helper, or without a name the agent itself |
| `{"set": {"name", "value"}}`, `{"delete": {"name"}}` | |
| `{"append": {"name", "items"}}`, `{"cut": {"name", "count"}}` | `cut` takes items off the front |

**A tag** is a number or a text, and says which effect an event ends. Numbers are the adapter's own: it counts
the turn's waits, and cancels them when the turn ends, since the program that waited is gone. A text is a name
that the program chose, and its wait outlives the turn. Its end then goes into the turn that asked if that is
still open, and otherwise begins a new one.

**A call** goes to an address of its own, or to one of the agent's tools: `tool:crm/customers/42` is the address
of the tool `crm` as the agent has it now, and what follows. The program never sees that address. It never sees a
key either: where a header's value is `tool:NAME`, or ends in it as `Bearer tool:NAME` does, the key of that
tool goes. `sending` is `once`, `keyed` or `repeat`: how often it may go out if nobody knows whether it did.
With `room`, the largest answer, and `deadline` these can only ask for less than the tool allows.

### Running a turn again

To run a turn again, hand the saved events to a fresh program one by one, each with its saved time, seed and
`left`. Every outcome has to be the same text as before.

Nesting too deep ends in JavaScript's own `RangeError`, at the same depth everywhere, as long as the host
leaves WebAssembly 8 MiB of stack: twice what the deepest nesting takes that we know of. The thread needs more
than that, or a program can end the process. NaNs have to be canonical, and relaxed SIMD off.

What a program draws at random while its start is made is the same in every agent that begins from it.

## What a library builds on

`process.getBuiltinModule("colossal")`, which the rig's agents import as `colossal`, has only what the kernel has.
[Our library](../sdk/README.md) makes something nicer of it.

| | |
|---|---|
| `agent(onMessage, onEvent)` | Called once, while the program loads. `onMessage(body, context)` gets each message that begins a turn, and what it returns is the turn's result. `onEvent(event, context)` gets every other event that nothing in the program waits for, as it is above |
| `context` | `state`, `limits`, `turn` as above, and for a message `from` |
| `limits` | `left()`, and `signal`, which aborts once half of the turn's time is spent |
| `state` | `get`, `set`, `delete`, and `list(name)` with `length`, `all`, `append` and `cut` |
| `fetch(url, {colossal: {name, sending, room, deadline}})` | `fetch` as everywhere, and what only a call here can say |
| `ask(question, {deadline, room, name, signal})` | Promises what a person says |
| `receive({deadline, name, signal})` | Promises `{from, body}` |
| `timer(name, at)` | Outlives the turn, as `setTimeout` doesn't |
| `cancel({call: name})` | Also of a wait from an earlier turn |
| `send(to, message)`, `make(name, message, {program, within})`, `end(name)` | |

What it has to do:

- **Give a wait a name if its end matters after the turn,** and a new name each time, as with `turn.number` in it.
  The end of a wait that was cancelled may be on its way, and would be taken for that of the next.
- **Take the end of a named wait in `onEvent`.** The turn that asked is over, and its program gone. What it still
  has to know belongs in the state.
- **Look at `code`, not at `error`.** `fetch` throws a `TypeError` as everywhere, and its `cause` has the code.
  A call that ended as `unknown` must not go out again without a thought.
- **Set a deadline** for a person and a message: the kernel wants one.
- **End a long turn early.** All of a turn runs again after a crash, and only `left.time` is left for it. At half
  of that, save what matters and go on in a turn of its own, as with a timer.
- **Expect errors where something is asked:** a second wait with the same name, a deadline that is no whole number,
  and more than 8 MB from one step throw at once.

## What programs don't get

- Files, processes and sockets. Node's modules for them can be imported, and name themselves when used.
- `Intl`. Dates and numbers come out in one format, whatever a program asks for.
- `import()` of a name that is made up while running. The bundler has to see it.
- Pieces of an answer as they arrive. A streamed answer comes whole.
