<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/logo/colossal-dark.svg">
    <img src="docs/assets/logo/colossal.svg" width="440" alt="Colossal">
  </picture>
</h1>

<p align="center">
  <strong>Run more agents on fewer machines.</strong><br>
  Colossal runs AI agents on machines of your own and saves every step they take.
</p>

<p align="center">
  <a href="https://github.com/shamsu07/colossal/actions/workflows/ci.yml"><img alt="CI on main" src="https://github.com/shamsu07/colossal/actions/workflows/ci.yml/badge.svg?branch=main"></a>
  <a href="docs/roadmap.md"><img alt="Status: experimental" src="https://img.shields.io/badge/status-experimental-985212?labelColor=253B33"></a>
  <a href="LICENSE"><img alt="FSL-1.1-ALv2 license" src="https://img.shields.io/badge/license-FSL--1.1--ALv2-005231?labelColor=253B33"></a>
</p>

<p align="center">
  <a href="#what-you-get">What you get</a> &nbsp;·&nbsp;
  <a href="#what-an-agent-looks-like">An example</a> &nbsp;·&nbsp;
  <a href="#how-it-works">How it works</a> &nbsp;·&nbsp;
  <a href="#how-far-we-are">How far we are</a> &nbsp;·&nbsp;
  <a href="#try-010">Try 0.1.0</a>
</p>

An AI agent is a program that asks a model what to do next and uses tools to do it. Most of its life it
waits, for the model or for a person to say yes. Colossal runs such programs. You start with one agent
on a laptop, and we are building it so that the same software can one day run a billion of them, for
customers who don't trust each other.

You install it on one machine, or on three if it has to survive the loss of one. It doesn't need
Kubernetes or a database.

> [!IMPORTANT]
> Colossal is young and not ready for production. This page describes version 0.2.0, which we are
> building right now. You can already [try 0.1.0](#try-010), the first version of the engine
> underneath, but it only runs agents that were compiled to WebAssembly.
> [How far we are](#how-far-we-are) says what works today.

## What you get

- When a machine dies, another one carries on from the last saved step. An answer that was saved is
  never paid for a second time.
- A waiting agent takes up only what it has to remember, around 50 KB on a disk, and no memory at all.
  It can wait three days for a person's answer and then go on in the middle of a function.
- You set a limit in dollars for one agent, for a customer, or for everybody together. The money is
  set aside before a call goes out, so a thousand agents asking at the same moment can't overspend.
- Each customer has a wall around its agents, and can put up more walls inside, say one for each
  project. Nothing gets through a wall unless both sides allow it. And an agent never sees an API key.
- Some things must not happen twice, like booking a flight. You mark such a tool, and Colossal calls
  it at most once. If the answer gets lost on the way, a person decides what to do.
- You keep writing agents the way you do now, in TypeScript, by hand or with a framework. A program
  in Python (or any other language) can stay where it is and go through Colossal for its models and
  tools. It then gets the money limits and the walls as well.

## What an agent looks like

This is how it will look in 0.2.0, with [Vercel's AI SDK](https://ai-sdk.dev):

```ts
import { agent } from "colossal";
import { generateText, stepCountIs } from "ai";
import { createAnthropic } from "@ai-sdk/anthropic";

const anthropic = createAnthropic({ apiKey: "tool:anthropic" });

export default agent(async (message, { state, tools }) => {
  const talk = state.list("talk");
  talk.append({ role: "user", content: message });

  const result = await generateText({
    model: anthropic("claude-opus-5-6"),
    messages: talk.all(),
    tools,
    stopWhen: stepCountIs(50),
  });

  talk.append(...result.response.messages);
  return result.text;
});
```

It is an ordinary function. The list called `talk` is saved, so the agent remembers the conversation
the next time somebody writes to it. `tool:anthropic` is only a name: Colossal puts the real key in on
the way out, where the agent's code can't see it.

While the model is thinking, this function isn't running anywhere. That is why one machine can hold so
many agents.

## How it works

1. Somebody sends the agent a message. Two of the three machines write it to disk, and then the
   sender hears that it was accepted.
2. The agent's code runs in a locked process that has no files and no network. It runs until it has
   to wait. Then it hands over a list of what it wants: store this, ask that model, write to that
   agent.
3. Colossal checks the list against the agent's rights and its money, and saves it. Only now do the
   calls go out.
4. The answer comes back and is saved too. The code goes on from there.

Between steps 3 and 4 the program can be thrown away. When the answer is in, a fresh copy starts from
the beginning and gets all the saved answers again, in the same order, which brings it to exactly the
same place. After ten answers this took between 2 and 52 milliseconds in our tests, depending on the
framework. A crash is handled the same way as an ordinary wait.

Browsers, whole computers and long calculations stay outside. An agent uses them as tools.

The full story, with the numbers and the choices we decided against, is in
[the design](docs/design/kernel.md). [Boundaries](docs/design/boundaries.md) explains the walls.

## How far we are

| Version | What it can do | State |
| --- | --- | --- |
| 0.1.0 | Runs agents in Rust or Go, compiled to WebAssembly, on one or three machines, survives crashes, marks each call so that a tool can spot a repeat, makes backups, and replays what happened | [Released](CHANGELOG.md) |
| 0.2.0 | Agents in TypeScript or JavaScript with their frameworks, money limits, walls inside walls, an HTTP address for people and for programs that run elsewhere | We are building it |
| Later | Clusters that grow and shrink, backups that happen by themselves, computers and browsers that agents can rent | [Planned](docs/roadmap.md) |

We measured 0.1.0 on three small AWS machines. Together they take in 31,600 to 36,200 small messages a
second. We also cut the power of the busiest machine five times. The other two took over within 2.4
seconds when we timed it, and nothing that had been accepted was lost.
[Its measurements](https://github.com/shamsu07/colossal/blob/v0.1.0/docs/measurements.md) have all the numbers, the bad
ones too. [Those of 0.2.0](docs/measurements.md) are with the code.

For 0.2.0 we first tried the riskiest idea, starting a program over from its saved answers. The AI SDK,
Anthropic's SDK, LangGraph.js and the OpenAI Agents SDK all came through a first trial with their code
unchanged. The model's answers were made up, and there was one call at a time. We are running harder
tests now.

## Try 0.1.0

The demo starts 10,000 small agents, stops everything while all of them are waiting, starts again and
checks that none of them lost its place. It takes a few seconds and needs no API key.

On [Linux 6.8 or later](docs/linux-checks.md#supported-kernels) on x86-64:

```sh
curl -LO https://github.com/shamsu07/colossal/releases/download/v0.1.0/colossal-0.1.0-x86_64-linux.tar.gz
tar -xzf colossal-0.1.0-x86_64-linux.tar.gz
./colossal-0.1.0-x86_64-linux/colossal demo
```

On a Mac you have to build it. That needs [rustup](https://rustup.rs/), the Xcode command line tools and
`brew install protobuf`. On Debian or Ubuntu it needs
`sudo apt install build-essential protobuf-compiler` besides rustup.

```sh
git clone --branch v0.1.0 https://github.com/shamsu07/colossal.git
cd colossal
cargo build --release --locked --bins
./target/release/colossal demo
```

The [guide of 0.1.0](https://github.com/shamsu07/colossal/tree/v0.1.0#run-a-cluster) shows how to run
three machines, and has an agent in Rust and one in Go. Later releases run neither, and can't open what
0.1.0 has saved.

## Documentation

| If you want to know | Read |
| --- | --- |
| What we are building, and why this way | [The kernel](docs/design/kernel.md), [Boundaries](docs/design/boundaries.md) |
| How to try what becomes 0.2.0, if you build it yourself | [Start here](docs/start.md) |
| What is done and what comes next | [Roadmap](docs/roadmap.md) |
| How fast it is, and what happens when things break | [Measurements](docs/measurements.md), [Linux checks](docs/linux-checks.md) |
| What to do when a disk dies, and how to back up | [Keeping a cluster](docs/keeping.md) |
| How programs talk to it | [HTTP](docs/http.md) |
| What 0.1.0 promises | [Its documents](https://github.com/shamsu07/colossal/tree/v0.1.0/docs) |

## Contributing

[CONTRIBUTING.md](CONTRIBUTING.md) explains how the code is laid out and the rules we follow. Before you
send something, run:

```sh
cargo fmt --check
scripts/check-lengths.sh
cargo clippy --all-targets -- -D warnings
cargo test
```

Found a bug? [Open an issue](https://github.com/shamsu07/colossal/issues) with the commit, your system
and the steps to see it. If a simulation test failed, add the seed it printed.

## License

Colossal is [fair source](https://fair.io/about/). Its code is under the
[Functional Source License 1.1](LICENSE), and each version moves to Apache 2.0 two years
after we publish it.

You can run Colossal for free, in production and at any size, on your own machines or
rented ones. You can change it, and you can build products on it and sell them. You can't
sell Colossal itself, hosted or not, or a product made from it that does much the same.
The license has the exact terms.

A product may let its customers add agents of their own if they buy it for something else,
such as customer support. If what they buy is a place to run agents,
[ask us](https://github.com/shamsu07/colossal/issues) first.

The examples and the documentation are under the [Apache License 2.0](licenses/Apache-2.0.txt), so
you can copy them into your own code. So is everything we published before the license changed,
including 0.1.0. See [NOTICE](NOTICE) for attribution.

The rhino logos are under neither license. You may copy, display, and distribute
them unchanged to identify Colossal, including in forks. Other uses require permission.
