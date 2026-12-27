# Agents in TypeScript

This library is for writing agents, and [its client](#the-app-around-the-agents) for the app around them.

An agent is a function that gets a message and returns a reply. Write it by hand or with a framework: only the
wrapper is ours.

```ts
import { agent } from "colossal";

export default agent(async (message: string, { state }) => {
  const talk = state.list("talk");
  talk.append(message);
  return `That was message ${talk.length}.`;
});
```

| Example | Shows |
|---|---|
| [assistant.ts](examples/assistant.ts) | A conversation on the AI SDK |
| [support.ts](examples/support.ts) | A payment that a person has to agree to, and that never goes out twice |
| [researcher.ts](examples/researcher.ts) | Helpers that work side by side, each behind a wall |
| [by-hand.ts](examples/by-hand.ts) | No framework, and no turn that waits |
| [writer.ts](examples/writer.ts) | A model whose words people see while they come |
| [app.ts](examples/app.ts) | The web page around the writer |

## What a handler gets

| Name | What it does |
|---|---|
| `from` | Who wrote the message: `{ agent }` or `{ caller }`. A helper of its own has its name in `helper`, too |
| `id` | The agent's own id |
| `state` | `get`, `set` and `delete` for values; `list(name)` with `all`, `append`, `cut` and `length` |
| `ask(question, until?)` | Asks a person, and waits a week if you say nothing else |
| `sleep(until)` | Waits: `"3 days"`, milliseconds or a `Date` |
| `receive(until?)` | Takes the next message into this turn, and waits an hour if you say nothing else |
| `send(id, message)` | Writes to another agent |
| `helpers` | `make`, `send` and `end` for agents of its own, by name |
| `later` | `fetch`, `ask` and `wake` whose end comes as an event, also after the turn; `cancel` |
| `tools` | The tools of all MCP servers that the program names |
| `left()` | What is left of the money, the storage and the turn's time |
| `signal` | Aborts once half of the turn's processor time is spent |

`fetch`, timers, the clock and random numbers are the usual ones. There are no files, processes, sockets and no
`Intl`, and an answer that a provider streams arrives whole. Whoever wants none of this library finds what it is
built on in the [built-in module](../engine/README.md).

## What a turn does

A turn begins with a message or an event and ends when the handler returns. Whenever it waits for something
outside, the program may be thrown away, and later runs again from the saved answers to the same place. So:

- **Keep nothing in global variables** from turn to turn. Keep it in `state`.
- **When the handler returns,** whatever it started without waiting for it is cancelled. Only what it started
  with `later` goes on, and ends in an event for the second function that `agent` takes.
- **When it throws,** the state is as it was before the turn, and what the program asked for since its last wait
  doesn't happen. Calls and messages that went out earlier can't be taken back.
- **A reply goes to callers outside.** Another agent gets nothing by itself, or two could answer each other for
  ever. Write to it with `send(from.agent, ...)`.
- **Helpers live behind a wall.** They and their maker can write to each other. Any other agent takes an open door.

## When something comes to nothing

`fetch` and `ask` throw, often inside of a framework's own error. `reasonOf(error)` finds out why:

| Reason | What it means |
|---|---|
| `refused` | No tool of the agent allows the call |
| `noMoney` | It could have cost more than is left. The message says at which level |
| `unknown` | It went out, and nobody knows whether it happened. To repeat it may do the thing twice |
| `timedOut` | Nothing came before the deadline |
| `tooLarge`, `unreadable` | There was an answer, but not one that could be handed on |
| `failed` | It didn't happen |

`fetch(url, { colossal: { sending: "once" } })` makes a call that is never repeated, whatever its tool allows.

## Tools

A tool is an entry of the agent's boundary. `fetch("tool:crm/customers/42")` calls the one named `crm`. The
address and the key stay outside. In place of a key write the tool's name, as in `apiKey: "tool:anthropic"`.

`await mcp("github")` brings the tools of an MCP server in the form that the AI SDK takes. Name a server outside
of the handler, as in `mcp("github");`, and its tools are in every handler's `tools`, as `github_search` and so
on. The agent's state keeps the list for as long as the server says, or an hour.

## The app around the agents

`colossal/client` writes to agents from outside, from a web server for one. It needs nothing but `fetch`.

```ts
import { connect } from "colossal/client";
import type writer from "./agents/writer.ts";

const colossal = connect({ address: "https://colossal.example", key: process.env.COLOSSAL_KEY ?? "" });
const anna = colossal.agent<typeof writer>("anna", { program: "writer" });

console.log(await anna.ask("Write a line about rhinos."));

for await (const part of anna.stream("And one about owls.")) {
  if (part.kind === "text") process.stdout.write(part.text);
}
```

The agent is made with its first message, since `program` says what it runs. Its type gives messages and replies
theirs, and none of its code gets into the app. The key can do all that its owner may, so keep it on the server.

| Name | What it does |
|---|---|
| `ask(message)` | Writes to the agent and waits for the reply |
| `send(message)`, `reply(id)` | The same in two steps. The first returns the message's id once it is saved |
| `stream(message)` | Brings the words of the agent's models while they come, and at last the reply |
| `look()` | How the agent stands, what it waits for, and why it does nothing |
| `value(name)`, `values()`, `list(name)`, `lists()` | What it keeps in its `state` |
| `hold()`, `resume()`, `end()` | Keeps it from working, lets it go on, and ends it for good |

`colossal` itself has `agents()`, and `stuck()` for all that waits for a person: `answer(question, value)` answers
a question, and `agree(call)` and `refuse(call)` decide about a call. `in("support/eu")` is the same for another
place.

- **Nothing happens twice.** If an answer is lost, the client sends the same again under the same id, to the next
  machine if you gave it several addresses. After a minute without any answer it throws.
- **A reply may take days.** `ask` and `reply` wait for as long as it takes, or until your `signal` says stop, as in
  `ask(message, { signal: AbortSignal.timeout(30_000) })`. The agent goes on all the same.
- **If your program may restart meanwhile,** make the id yourself with `newId()`, keep it, and send the message
  with `{ id }`. After the restart `reply(id)` waits for the same reply, which is kept for an hour. An id can be sent
  again for an hour, too.
- **A stream says what it lacks.** At `again` a call starts over, so forget what it said. At `missed` some words are
  gone. The reply at the end is always whole.
- **Words come only from a model that is asked for a stream,** as with `streamText` in [writer.ts](examples/writer.ts).

What goes wrong is a `ColossalError`. Its `code` is one of [those of the cluster](../docs/http.md#errors),
or `failed`, `put_aside` or `deleted` if nobody replies, and `unreachable` or `not_colossal` if no cluster answers.
If `canRetry` is true, try again later with the `id` of the error. Otherwise something else has to change first.
Only your own `signal` throws its own reason, and a key, an address or a message that can't be one a `TypeError`.

## Bundling

`colossal-bundle agent.ts` makes one script of an agent and all that it imports, `dist/agent.js`, and loads it
once to see that it works. It warns where your own files use what an agent hasn't got. It doesn't check types:
run `tsc` for that. If a running agent throws, this finds the lines in your files:

```sh
colossal-bundle --lines dist/agent.js.map < error.txt
```

## Working on the library

The tests run agents in the [engine](../engine/README.md), so build that first.

```sh
npm ci --ignore-scripts
npm run check           # formatting, lints and types, also those that must not compile
npm test
npm pack                # the package, with the engine in it
```

The tests in `test/cluster` need three machines, which this starts, stops and kills:

```sh
cargo test --release --test server an_app_in_javascript
```

The package isn't on npm, since its name there isn't settled. Before it goes there, it also needs the notices of the
[engine's C library](../engine/README.md). Those of all other code in it are in `dist/engine/licenses`.
