<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/logo/colossal-dark.svg">
    <img src="docs/assets/logo/colossal.svg" width="440" alt="Colossal">
  </picture>
</h1>

<h3 align="center">Infrastructure for a billion AI agents.</h3>

<p align="center">
  Colossal runs agents on machines of your own. It locks each one in,<br>
  saves every step it takes, and is designed to grow from a laptop to a billion of them.
</p>

<p align="center">
  <a href="https://github.com/shamsu07/colossal/actions/workflows/ci.yml"><img alt="CI on main" src="https://github.com/shamsu07/colossal/actions/workflows/ci.yml/badge.svg?branch=main"></a>
  <a href="docs/roadmap.md"><img alt="Status: experimental" src="https://img.shields.io/badge/status-experimental-985212?labelColor=253B33"></a>
  <a href="sdk/README.md"><img alt="Agents in TypeScript" src="https://img.shields.io/badge/agents-TypeScript-005231?labelColor=253B33"></a>
  <a href="LICENSE"><img alt="FSL-1.1-ALv2 license" src="https://img.shields.io/badge/license-FSL--1.1--ALv2-005231?labelColor=253B33"></a>
</p>

<p align="center">
  <a href="#scale">Scale</a> &nbsp;·&nbsp;
  <a href="#security">Security</a> &nbsp;·&nbsp;
  <a href="#reliability">Reliability</a> &nbsp;·&nbsp;
  <a href="#how-it-works">How it works</a> &nbsp;·&nbsp;
  <a href="#try-it">Try it</a> &nbsp;·&nbsp;
  <a href="#how-far-we-are">How far we are</a>
</p>

<table>
  <tr>
    <th width="33%"><h3>Scale</h3></th>
    <th width="33%"><h3>Security</h3></th>
    <th width="33%"><h3>Reliability</h3></th>
  </tr>
  <tr>
    <td valign="top">
      Agents mostly wait, and one that waits takes no memory. A million of them, asleep on one disk, are ready in
      milliseconds.
    </td>
    <td valign="top">
      We treat an agent's code as an attacker's. It runs in a locked process without files, network or keys, and each
      customer has walls around its agents.
    </td>
    <td valign="top">
      Two of three machines have a step on disk before anything leaves. If one dies, another goes on from there.
    </td>
  </tr>
</table>

You need no Kubernetes and no database. Agents are written in TypeScript or JavaScript, by hand or with a framework you
already use.

> [!IMPORTANT]
> Colossal is young and not ready for production. This page describes 0.2.0, which isn't released yet, so you
> [build it yourself](#try-it). [How far we are](#how-far-we-are) says what is tested and what isn't.

## Scale

Between two steps an agent is only rows on a disk. A file with a million small agents asleep
[opens in 3 to 13 ms and then takes 1.6 MB of memory](docs/measurements.md#the-state). Only the busy ones need a processor.

| Agents | Busy at once | Machines | What they cost a month | |
|---|---|---|---|---|
| 10,000 | 100 | 3 small ones | $261 | 0.2.0 |
| A million | 10,000 | 3 to 11, depending on the framework | $520 to $1,903 | Needs [later steps](docs/roadmap.md) |
| A billion | 10 million | 655 to 6,797 | $227,000 to $2.4 million | What we design for |

These are [estimates](docs/design/kernel.md#5-the-sums) from steps that we measured and the list prices of AWS. Copies
between data centres come on top, about $1,050 at a million agents. The model's bill is far higher than all of it. In
0.2.0 one machine runs all agents and the other two stand by. Clusters that grow and shrink come after that.

## Security

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/readme/walls-dark.svg">
    <img src="docs/assets/readme/walls.svg" width="860" alt="A cluster holds two clients, and each client holds its customers with their agents. Every wall has a limit in dollars.">
  </picture>
</p>

- **Two locks on every agent.** Its code runs in WebAssembly, inside a process that Linux has locked: no files, no
  network, and only the few system calls it needs. Each customer's code has processes of its own.
- **Walls inside walls.** Your customers can have customers of their own. Something gets through a wall only if both sides
  allow it, and nobody above a private wall can read what is inside.
- **Keys stay out of reach.** An agent knows the name of a tool, never its key. Another locked process puts the key in on
  the way out.
- **Limits in dollars.** The money is set aside before a call goes out, at every wall around the agent. So a thousand
  agents that ask at the same moment can't overspend.

[Boundaries](docs/design/boundaries.md) explains the rules.

## Reliability

An agent is a function. This one asks a person before it books anything, and waits up to three days for the answer:

```ts
import { agent } from "colossal";

export default agent(async (message: string, { ask, state }) => {
  const answer = await ask(`Book ${message}?`, "3 days");
  if (answer !== "yes") return "Then I won't.";
  state.list("booked").append(message);
  return `Booked ${message}.`;
});
```

Stop the program while it waits, and start it again. The function goes on in the middle, at the same `await`:

```console
$ colossal dev agent.ts
> a table for two
agent asks, and gives up in 2 days:
    Book a table for two?
> ^C

$ colossal dev agent.ts
agent asks, and gives up in 2 days:
    Book a table for two?
> yes
Booked a table for two.
```

On three machines nobody has to start it again. If one of them dies, another takes over from the last saved step.

- **A saved answer is paid once.** Each answer from a model is saved before the agent sees it. After a crash the agent
  gets the saved one. Only a call that was still out may have to go out again.
- **Some things happen once.** Mark a tool that books or pays, and Colossal calls it at most once. If the answer gets lost
  on the way, a person decides what to do.
- **We break it on purpose.** Our tests kill and freeze machines, workers and doors for an hour while agents work, and a
  simulated network loses, repeats and delays their messages. [What came of it](docs/measurements.md#an-hour-of-kills)

## How it works

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/readme/step-dark.svg">
    <img src="docs/assets/readme/step.svg" width="860" alt="A message is saved on two of three machines, one step of the agent's code runs in a locked process, and only then do calls go out to models and tools. Their answers are saved too.">
  </picture>
</p>

1. Somebody writes to an agent.
2. Two of the three machines write the message to disk. Only then does the sender hear that it was accepted.
3. The agent's code runs in a locked process until it has to wait. It can't call anyone itself. It hands over a list of
   what it wants: keep this, ask that model, write to that agent.
4. Colossal checks the list against the agent's rights and its money, and saves it. Now the calls go out.
5. The answers come back and are saved too, and the code goes on.

While it waits, the program is thrown away. When the answer is there, a fresh copy runs from the beginning and gets all
saved answers again in the same order, which brings it to exactly the same place. So a crash is nothing special: it is
handled like any other wait.

Browsers, whole computers and long calculations stay outside. An agent uses them as tools.

## Try it

You need a Mac or Linux, and [Node.js](https://nodejs.org) 24 or later. Until 0.2.0 is released you
[build it yourself](docs/start.md#build-it-yourself), which takes some minutes. Then:

```sh
mkdir hello && cd hello
colossal dev agent.ts
```

It offers to write a first agent for you. A made-up model answers, so you need no API key and it costs nothing. With
`ANTHROPIC_API_KEY` or `OPENAI_API_KEY` in the environment a real one does, for $1 a day at most.
[The guide](docs/start.md) goes on from there, up to three machines.

<details>
<summary><strong>An agent with the AI SDK</strong> (Anthropic's SDK, the OpenAI Agents SDK and LangGraph.js run unchanged, too)</summary>

<br>

```ts
import { createAnthropic } from "@ai-sdk/anthropic";
import { generateText, stepCountIs } from "ai";
import { agent } from "colossal";

const anthropic = createAnthropic({ apiKey: "tool:anthropic" }); // the name of a tool, never a key

export default agent(async (message, { state, tools }) => {
  const talk = state.list("talk");
  talk.append({ role: "user", content: message });
  const result = await generateText({
    model: anthropic("claude-opus-5-6"),
    tools,
    messages: talk.all(),
    stopWhen: stepCountIs(50),
  });
  talk.append(...result.response.messages);
  return result.text;
});
```

The list `talk` is saved, so the agent remembers the conversation. Colossal puts the real key in on the way out.
[More examples](sdk/examples): a payment that a person has to agree to, helpers that work side by side, and a web page
that shows a model's words as they come.

</details>

## How far we are

| Version | What it does | State |
|---|---|---|
| 0.1.0 | Runs agents in Rust or Go, survives crashes, replays what happened | [Released](https://github.com/shamsu07/colossal/tree/v0.1.0#readme) |
| **0.2.0** | Agents in TypeScript and JavaScript, frameworks, dollar limits, walls inside walls, HTTPS for people and apps | Being tested |
| Later | Clusters that grow and shrink, backups that happen by themselves, computers and browsers for rent | [Planned](docs/roadmap.md) |

0.2.0 can't run the agents of 0.1.0 or open its data.

| Measured of 0.2.0 so far | Result |
|---|---|
| A message is saved on two of three small AWS machines | [2.4 ms](docs/measurements.md#three-machines-on-aws), and we want 1.5 |
| A JavaScript agent replies, on the same machines | [4.0 ms](docs/measurements.md#three-machines-on-aws) |
| A program is back at the same place after ten saved answers | 2 to 52 ms, depending on the framework |
| Calls of JavaScript agents in an hour in which we killed or froze something 4,882 times | [586,564](docs/measurements.md#an-hour-of-kills), none sent more often than allowed |

Not done yet: a real model hasn't been called, nobody has cut the power of a machine that runs 0.2.0, and
nobody outside the project has attacked the walls. [The roadmap](docs/roadmap.md) says what each kind of use still needs.

## Documentation

| If you want to | Read |
|---|---|
| Go from an empty directory to three machines | [Start here](docs/start.md) |
| Write agents, or an app around them | [The library](sdk/README.md) |
| Talk to a cluster from any language | [HTTP](docs/http.md) |
| Back up, or replace a dead disk | [Keeping a cluster](docs/keeping.md) |
| Know why it is built this way | [The design](docs/design/kernel.md), [Boundaries](docs/design/boundaries.md) |
| See all numbers, the bad ones too | [Measurements](docs/measurements.md) |

## Contributing

[CONTRIBUTING.md](CONTRIBUTING.md) explains how the code is laid out, the rules we follow and the checks to run. Found a
bug? [Open an issue](https://github.com/shamsu07/colossal/issues) with the commit, your system and the steps to see it.
If a simulation failed, add the seed it printed.

## License

Colossal is [fair source](https://fair.io/about/), under the [Functional Source License 1.1](LICENSE). Each version moves
to Apache 2.0 two years after we publish it.

You can run it for free, in production and at any size, on your own machines or rented ones. You can change it, and you
can build products on it and sell them. You can't sell Colossal itself, hosted or not, or a product made from it that
does much the same. The license has the exact terms.

A product may let its customers add agents of their own if they buy it for something else, such as customer support. If
what they buy is a place to run agents, [ask us](https://github.com/shamsu07/colossal/issues) first.

The examples and the documentation are under the [Apache License 2.0](licenses/Apache-2.0.txt), so you can copy them into
your own code. So is everything we published before the license changed, including 0.1.0. See [NOTICE](NOTICE) for
attribution. The rhino logos are under neither license. You may copy, display, and distribute them unchanged to identify
Colossal, including in forks. Other uses require permission.
