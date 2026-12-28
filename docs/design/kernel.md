# The kernel

Status: agreed on 25 December 2026. The [roadmap](../roadmap.md) says how much of it is built.

A number marked (m) was measured by us and one marked (e) is an estimate. Everything else is arithmetic from those, or
a limit we choose. Measured means on small AWS machines with two virtual processors (m7i-flex.large) unless it says
Mac. Prices are AWS list prices of December 2026.

Words used all through:

- **Agent**: a program that takes messages, talks to models and tools, keeps state, and mostly waits.
- **Turn**: what an agent does from an event until its code says it is done. **Step**: one short run of that code,
  from one wait to the next. A turn is one step or many.
- **Boundary**: a wall with agents, people, keys and limits inside it. Boundaries nest.
- **Client** and **customer**: a client runs its agents on a cluster, and a customer is a client's customer. Both are
  boundaries.
- **Cluster**: the machines that run Colossal together. **Log**: the ordered list of everything that happened, kept on
  three machines. One entry is a **record**.
- **Partition**: a range of agent ids whose rows are stored together and move together.

## 1. What we are building

Colossal runs AI agents for many owners who do not trust each other, on machines that you own. The model is outside,
and so are the heavy tools. The kernel is the part below everything else. It keeps each agent's state, runs its code
in short steps, makes its calls, counts its money, and holds the walls.

It makes five promises. They are in order: when two of them pull against each other, the earlier one wins.

1. **Saved stays saved.** Once a step is saved, no single machine's death loses it, does it twice, or makes you pay
   again for an answer that was already there.
2. **The walls hold.** We treat an agent's code as an attacker's. Boundaries start closed, have a lock on each side,
   and only ever hand down less power than they have. Nobody above a private boundary reads what is inside.
3. **Waiting is almost free.** An agent that waits for a person is about 50 KB on a disk and nothing in memory.
4. **One program for every size.** A laptop, three machines and a thousand run the same program and the same file
   formats. You need no Kubernetes and no database, and an object store only to grow past about ten machines.
5. **Any way of writing.** TypeScript by hand, a framework you already use, or a program in any language that runs
   somewhere else and goes through us for its models and tools.

| What the design rests on | Number | |
|---|---|---|
| Saving something on three machines | 1.35 to 1.88 ms at the median, with 31,600 to 36,200 small messages a second | m |
| A step that reads 48 KB of named state, program start and clean-up included | 0.19 ms | m |
| A step of a framework whose program stayed in place | 1.6 ms (Anthropic SDK) to 8.5 ms (OpenAI Agents SDK) | m |
| Running a turn again from its saved answers, at the tenth answer | 1.8 ms by hand, 16 to 52 ms with a framework | m |
| Memory of an open turn whose program stays in place | 1.0 to 1.4 MiB by hand, 2.9 to 10.6 with a framework | m |
| A million agents written by hand, 10,000 of them busy | three machines for $520 a month, and $1,051 for copies between zones | e |
| A billion agents, ten million busy | 730 machines written by hand, 2,000 to 6,800 with today's frameworks | e |
| Tokens at a million agents | $0.8 to $4.1 million a month, against about $1,800 for everything of ours | e |

The last line steers many choices below. The model's bill is at least 450 times ours, so the cheapest thing we can do
for anyone is never to ask a model twice for the same answer.

**The first release** (0.2.0, after step 5 of section 9) is one program for a laptop or for three machines. It runs
TypeScript agents, lets everything else in through the exit, and has nested private walls, hard money limits,
streaming, history and replay. Three small machines for $261 a month then carry about 125 busy agents on the AI SDK,
or 700 written by hand (e).

## 2. The whole in one picture

```text
  people and programs            programs that run elsewhere
         |  HTTPS                        |  HTTPS, with a token for one agent
         v                               v
  +-- one machine --------------------------------------------------------+
  |  starter    opens the ports, starts the others, starts them again     |
  |                                                                       |
  |  door       TLS and HTTP; may ask, decides nothing                    |
  |    |                                                                  |
  |  node       the log, the state, the walls, the money                  |---> the same log on
  |    |  |  |                                                            |     two more machines
  |    |  |  +- compiler   makes machine code of a new version, then ends |
  |    |  +---- workers    one boundary's code each; no files, no network |---> a folder or a bucket:
  |    |                                                                  |     log and state, as a
  |  gateway    one key owner's keys and open calls                       |     backup, later as the
  |    |                                                                  |     main copy of the state
  |  dialer     checks the address, opens the connection                  |
  +----|------------------------------------------------------------------+
       v
  models, tools, and computers of other vendors
```

One message goes through it like this.

1. A person posts a message to any of the machines. Its door reads the request, and its node passes it to the machine
   that leads the agent's log.
2. That node checks the walls between the person and the agent, at most 31 records and about 3 µs (e), and writes the
   message into the log. When two of the three machines have it on disk, the door says "accepted".
3. The node gives a step to a worker of that boundary. If it has to start one, that and a step take 1.93 ms (m). The
   step holds the message, the small part of the agent's state, the time, and a seed for random numbers.
4. The worker runs the code until it waits or is done, and returns a list of effects: things to store, calls to make,
   messages to send. The node checks each one against the walls, the limits and the money, and saves them as one
   record.
5. Only now do the calls leave. The gateway of whoever owns the key puts the key in, and the dialer connects.
6. The answer streams back. Its pieces go straight to whoever is watching and are not saved. The whole answer is saved
   as an event, and the next step begins.

Four rules hold everywhere, and most of the rest follows from them.

- **Nothing leaves before it is saved.** No call, message or "accepted" goes out for something that a crash could
  still undo. It costs 2 ms in a step that comes every four seconds.
- **One place decides.** For each agent there is one machine at a time that leads its log. It alone runs the agent's
  steps, sends its calls and counts its money.
- **Processes hold nothing that matters.** Workers, compiled code, a program's memory and open connections can be lost
  at any moment. Everything needed to go on is in the log.
- **Everything that comes in is checked,** whether it is from a worker, a gateway, another machine or a file.

## 3. The parts

A part that isn't in the first release names the step of section 9 that brings it.

### 3.1 Agents, turns and steps

The kernel knows one thing about an agent's code: a step takes an input and returns effects, and says whether the turn
is `open`, `done` or `failed`. Everything about languages and frameworks sits above that line.

The **input** is the time, a random seed, the step's number, the code's version, the new events and what is left of its
limits. The first step of a turn also gets the small named values, the lengths of the lists and what the agent waits
for; after that the code knows what it did itself. During the step the code may also read more of its own state. Whatever the code can see is saved with the step or follows from what is saved;
otherwise a turn that runs again could take another path. The **effects** are:

| Effect | What it does |
|---|---|
| `set`, `delete` | Stores a named value of up to 1 MB. Small values, 64 KB in total, come along with a turn's first step |
| `append`, `cut` | Adds to the end of a list, or cuts its front off. A conversation is a list |
| `call`, `cancel` | Asks a model or a tool for something, under a tag, and says how often it may go out (3.5) |
| `send`, `publish` | A message to another agent; a piece of text for whoever is watching, which isn't saved |
| `ask` | A question to a person, with a deadline |
| `timer` | An event at a given time |
| `create`, `end` | Makes or ends a helper, or a boundary inside one's own |

**The rules of a turn**

1. An agent has one turn at a time. A turn starts with one or more events and the named state.
2. Inside the turn, the code sees the state as it was at the start plus its own writes. For everyone else those writes
   count when the turn is done. A failed turn leaves the state as it was.
3. Each step is saved, and then its calls and messages go out. A turn that fails later doesn't take them back.
4. While the turn waits, its program may be thrown away. To go on, a fresh copy of the same code gets the saved events
   one by one, in the order in which they were saved, each with its saved time, seed and what was left of the limits.
   What it asks for is compared with the hash of what was saved, and is not sent again. Then it gets the new event.
5. Answers to what the turn asked for come into the turn. Other messages wait in the inbox until it ends, unless the
   code asks for the next one. Every wait has a deadline, so two agents can't wait for each other for ever, and a
   person with the right to do so can end the turn.
6. New code starts with the next turn. An open turn finishes on the version it began with.
   A program has a name, and an agent keeps that name and no version. So one record brings a new version to all agents
   of a program, however many there are, and another one goes back to an earlier version.

Rule 4 lets a program with a plain `await` in the middle wait three days for a person and cost nothing. The saved
order matters. We ran 300 turns in plain JavaScript with up to eight calls open at once, cancelled calls and time
limits, and answered their 37,232 events in random order (m, Mac). Handed back in the saved order, every request and
every byte of memory came out the same. Handed back by call number, all 300 turns came out different. Then we ran four
frameworks and five agents that strangers wrote, 16,300 turns with up to 34 calls open, and nothing differed either
(m, Mac; [the rig](../../engine/README.md#what-the-rig-found) has the numbers). On Linux with an Intel processor, 40
turns of each agent came to the same outcomes as on the Mac (m), so machines can be mixed.

**What is kept.** For good: the named state, until the agent or its boundary is deleted. While a turn is open: its
events, answers, times, seeds, what the code was shown of its limits, its unfinished writes, and what it waits for.
For 7 days: the history, which is the records themselves. The program's memory is never needed.

**That memory is a cache, and the first release does without it.** Each answer then runs the turn again from its
start. Over a turn of 41 answers that is 6 to 138 ms of processor time a step (m), and near the limit below up to a
second before the next call goes out. A small team can afford it, and it makes the path we need after a crash the one
we use all day. A million agents can't (e), so step 6 leaves the program where it is, in its worker, for 60 seconds
after its last step: keeping 1 to 10 MiB is cheaper than running again if the answer comes within 33 to 100 seconds
(e). If open turns fill three quarters of a machine's memory, the longest waiting go first. One wake-up in a thousand
still runs again and is compared, and `colossal dev` always does it, so code that can't be repeated fails on its
author's desk.

**A turn has a limit: 1 second of processor time to run it again.** The node knows it, since it is the sum of the
turn's steps. That allows about 300 answers by hand, 160 with the Anthropic SDK, 140 with the AI SDK, 90 with
LangGraph and 70 with the OpenAI Agents SDK (e; the time grows with the square of the answers). At half the code is
told, which is saved like any other input, and at the limit the turn fails. A longer job is cut into turns: our
library ends one after every round, and code around a framework stores the messages in a list and goes on in a new
turn. The outermost boundary may raise the limit to 10 seconds.

**When a step fails**

1. If the code throws an error, the turn fails. Its events are put aside with the reason and a list of what the turn
   had already done, and the agent's maker is told. Nothing is tried again by itself, but for one case: if the very
   first step failed, nothing had gone out yet, so events that came together are tried one at a time. After three
   failed turns in a row the agent is **held**: it takes no steps and its inbox fills, until someone resumes it.
2. If the worker dies or passes a limit, the step runs once more, alone, in a new worker. If that dies too, the agent
   is held and its event is kept. The machine goes on. In 0.1.0 it stopped, which was right for one owner
   and would let one customer stop all the others. An agent whose program doesn't load on a new release is held too.
3. If a turn that runs again asks for something else than it did, it is held and `colossal why` shows both requests. A
   person can put the right version back, or end the turn, and then its answers go to the next one.
4. Crashes of customers' code never count against the machine, since anyone can make their own code crash. Every ten
   seconds the node runs a small agent of its own. If that one dies too, the machine gives up the lead to one that is
   well, if there is one.

| Limit | Normal | Most | | Limit | Normal and most |
|---|---|---|---|---|---|
| Processor time of a step | 150 ms | 1 s | | Events in a step | 256 or 1 MB, or one larger answer alone |
| Memory of a step, on top of the program's start | 64 MB | 256 MB | | Effects of a step | 1,000, and 8 MB together |
| A program's start | 256 MB | same | | Live helpers | 1,000 an agent |
| Running a turn again | 1 s | 10 s | | Open calls, timers and questions | 1,000 an agent |
| State of an agent | 1 GB | 1 GB | | Messages set off by one message | 1,000 in a chain |
| Answer to a call | 1 MB | 8 MB | | One sender's share of an inbox | a quarter; more waits with the sender |
| Inbox | 10,000 or 16 MB | same | | A request's id is remembered for | an hour; an older one is refused |
| Answers still owed to an agent | 64 MB | 256 MB | | What the steps of an open turn hold | 48 MB |
| | | | | What a turn sets and appends, with 2 KB on top for each | 16 MB, and as much replaced |

A program's start has a limit of its own because two of the five strangers' agents load a tokenizer that takes 127 MB
by itself (m). All runs of a program in one worker share the pages of its start that they don't write to.

**Room is set aside like money.** Before a call leaves, its longest allowed answer counts against the agent, its
boundaries and the disk. Without room, the call waits, and it is tried again after as long as it has waited, a second
at first and at most a minute. A tenth of the disk stays free for stopping, settling and repair.

### 3.2 How an agent is written

There are three ways, and nobody has to choose one for good.

| Way | What it is | Cost of a step (m) |
|---|---|---|
| By hand, over named state | Our library ends a turn after each answer; what matters is in named values and lists | 0.19 ms |
| By hand or with a framework, using `await` | One open turn from the message to the reply | 0.5 to 8.5 ms in place, 6 to 138 run again |
| Outside | Any program anywhere, with our address as its model's address (3.9) | none, it runs elsewhere |

An agent on the AI SDK looks like this. Only the first import, the wrapper and the name in place of the key are ours.

```ts
import { agent } from "colossal";
import { generateText, stepCountIs } from "ai";
import { createAnthropic } from "@ai-sdk/anthropic";

const anthropic = createAnthropic({ apiKey: "tool:anthropic" }); // the name of a tool, never a key

export default agent(async (message, { state, tools }) => {
  const talk = state.list("talk");
  talk.append({ role: "user", content: message });
  const result = await generateText({
    model: anthropic("claude-opus-5-6"), tools, messages: talk.all(), stopWhen: stepCountIs(50),
  });
  talk.append(...result.response.messages);
  return result.text;
});
```

**The adapter.** Frameworks expect a browser or Node. About 950 lines of ours and two libraries stand in for what they
use: `fetch`, timers, the clock, random numbers, streams, `AsyncLocalStorage` and a few Node modules (m). There are no
files, sockets or processes, and no `Intl`. An answer that a provider streams arrives whole. The clock stands still
during a step and random numbers come from the step's seed.

**An address belongs to a tool.** Frameworks write addresses into their requests, and we let them. A tool is an entry
in a boundary: a name, an address (scheme, host, start of the path), where the key goes, and who may use it. When code
calls `https://api.anthropic.com/v1/messages`, the node looks for a tool that covers it. If there is one, the gateway
replaces `tool:anthropic` by the real key. If there is none, the `fetch` fails with a reason the author can read. If
two tools cover the same address, the name in place of the key decides. So existing code runs unchanged, and an agent
still reaches only what its boundary was given.

| Where it runs | What |
|---|---|
| Inside | Vercel AI SDK 7.1, Anthropic SDK 1.25, LangGraph.js 1.8, OpenAI Agents SDK 0.25, code unchanged (m) |
| Inside after more of the adapter | Mastra 1.91 (loads, then misses one Node function), Google ADK, Strands |
| Outside, through the exit | Claude Agent SDK and Copilot's SDK, which start programs of their own; Python for now |

**The engine.** JavaScript runs in QuickJS, compiled to WebAssembly once and shipped, signed, with our release.
Customers hand in text. Their code runs once at deployment in a locked worker, and its memory at that moment becomes the
start of every later run. Making that start takes 66 ms for an agent on the AI SDK and 650 ms for the largest we tried.
Starting from it takes 0.6 ms and 9 ms (m, Mac). A machine makes at most four at once, and two of them for one client,
since a program may take ten seconds to say that it doesn't load. Compiling the engine takes 0.4 to 1.5 s (m), which we
do once for each release. A customer's own WebAssembly needs a yes from
the outermost boundary, because the known ways out of wasmtime start with a specially made module. Python inside waits
for a measurement: we know neither its memory nor its start.

### 3.3 The log and the state

**Saved** means that two of the log's three machines have the record, and all before it, on disk. On a laptop it is
one disk. We keep Raft, through raft-rs, as in 0.1.0. If the leading machine dies, another leads after 2.0 to 2.4 s (m).

**A machine with an empty disk** may be new, or may have forgotten what it promised: which records it has, and whom it
voted for. The others still count on that. If it took part at once, it could help a machine lead that lacks saved
records. So it first asks all others, twice. Whoever hears the first question counts on nothing any more that it
promised before. Only what they say after all have heard that counts: how far they are. Then it only follows, in no
earlier term than theirs. Until its own log has all that they had, it votes only for a machine whose log has that, and
doesn't try to lead. So the others go on even if the leader stops meanwhile. Nobody has to copy anything. Each journal
has a number, and what comes from an earlier one of the same machine no longer counts. All others have to answer, and
none of them may be filling its own disk. So a new cluster begins when all its machines are there, and after that a
majority is enough. If two disks are lost at once, the machines wait for a person, who goes on from a backup.

**One log at first.** It took in 35,200 small messages a second (m), and a million agents write about 5,600 records
(e). In a longer test with eight logs, agents handled about 20,500 messages a second (m). With a single order of
events every limit, wall and message is exact, and no protocol between logs is needed. The price is that one machine
runs all steps while two only copy. The ids are divided into 64 partitions from the start, cut between customers, so
that step 10 has something to move to new logs (3.10).

**Names.** An agent's id has 128 bits: client 32, customer 32, and 64 for the agent, a keyed hash of its name. The
first 24 of those 64 are its family. A helper copies them from its maker, so a family lies side by side in one
partition. The key of the hash is drawn when a cluster begins, and nobody outside sees it. The kernel works out every
id: people name a boundary and an agent in it, and an agent names its helpers. The name is kept next to the id and
compared, since with 64 bits two of a million names clash one time in 37 million. The second of two such names is
refused, and a helper, whose own part has only 40 bits, gets the next free id. An id is an address and gives no right to
anything. Each agent also carries its birth, the number of the record that made it, which is never used again. So a
late answer for a deleted agent can't reach a new one with the same name.

**The record.** Later parts need fields that can't be added afterwards, so they are there from the first day: about
160 bytes around what a record holds.

| Field | Bytes | What it is for |
|---|---|---|
| Length and checksum | 8 | A half-written record is noticed |
| Kind, format version, flags | 4 | A program that doesn't know a kind stops, it never skips it. Flags: packed, sealed |
| Key number and nonce | 28 | 0 means not sealed. From step 11 each boundary's text is sealed with its own key |
| Partition and its owner's count | 8 | A record from a partition's former owner is refused |
| Time | 8 | Never goes back within a partition |
| Boundary; agent and its birth | 32 | Whose it is |
| Step, code version, engine version | 16 | What ran |
| Seed; hash of the effects | 40 | What a turn that runs again must repeat |
| What the code was shown of its limits | 16 | A turn that runs again must see the same |

**The state** is what the log has made so far: rows in a redb file on each of the three machines, written by applying
records in order. There are rows for agents, values, list items, events, waits, timers, boundaries, people, tools,
counters and rentals. Each begins with its partition's number, so a partition can be copied alone, and each partition
keeps the sum of its rows' hashes, so two copies can be compared. Nothing about a waiting agent stays in memory.
redb's file doesn't shrink when rows are deleted, but new ones take their room. So what the file has beyond twice its
rows counts as free, as long as the disk itself has a quarter of its spare tenth.

**Requests are saved as what is new in them.** A request to a model repeats the whole conversation, but the log
already has the turn's longest request and the answers since. So zstd squeezes what a step asks for against those, and
only says where in them a piece stood before. The leader does so when it proposes the step, and every machine undoes it
when it applies the step, both against their own rows. The record names the rows, with a hash of them and of what was
squeezed. A machine whose rows don't fit has another state than the leader had, and stops. In jobs of 40 rounds that
came to 0.4 to 0.6 KB for each request of four frameworks, and to 0.8 to 1.3 KB with five tools a round ([measured on a
Mac](../measurements.md#what-the-log-takes)). 0.1.0 found only where a request starts to differ, and
got 5.1 KB.

For this a turn keeps the row of its longest request until one as long takes its place or the turn ends. A sleeping
agent keeps none, so a turn's first request is only squeezed by itself, and so are answers and people's texts.

**History** is the log itself, kept 7 days. Without a bucket it may fill a third of the disk: 4 days for a small team,
only two hours for a million agents (e). Beside it lies the state as it was where the history starts, since a step can
only be unpacked and run again on what it saw. `colossal replay` runs any step in it again and compares. A machine that
was away catches up from the same log. The oldest history goes sooner when less than 15% of the disk is free. Until the
state at history's start is kept too, replay begins with the first record, so it ends when that is gone.

### 3.4 Processes on a machine

| Process | How many | Holds | Can reach | Memory | Lives |
|---|---|---|---|---|---|
| starter (step 7) | 1 | the open ports | its children | 5 MB (e) | as long as the machine |
| door (step 5) | 1 | people's connections | the node | 50 KB a person (e) | until an upgrade |
| node | 1 | log, state, walls, money | disks, other machines, its children | 1 GB and caches (e) | until an upgrade |
| worker | one or more for each busy boundary | one boundary's code, from one maker | the node | 0.34 MiB (m), and open turns | while busy and 30 s more, 60 from step 6; an hour at most |
| compiler | none or 1 | a new version of someone's code | the node | up to 1 GB | one job |
| gateway | one for each owner of keys with calls open, at most 500 | that owner's keys | the dialer, the node | 2 MB (e), and 2 to 24 KiB a call (m) | while calls are open |
| dialer (step 7) | 1 | nothing | the outside only | 5 MB (e) | until an upgrade |

**The process is the wall, and WebAssembly is there for speed and exact repeats.** wasmtime published 94 [security
notices](https://github.com/bytecodealliance/wasmtime/security/advisories) in 2026, seven of them critical, so we act
as if the code in a worker could already run anything. A worker is a new program, started for one boundary and one
maker of code. Two projects of one customer don't share it, and neither do an agent and a helper that runs someone
else's code. It has no files (Landlock), no network, no rights, a memory cap, and an allow list of 15 to 20 system
calls, where 0.1.0 had a list of 15 forbidden ones. The machine runs without swap. So an agent that breaks out
finds only its own boundary. Two owners' keys never share a gateway.

**Workers stay for a while.** A step costs 0.31 ms in a worker that stays and 1.58 to 1.93 ms in one that ends after
it (m). A worker does one step at a time, and a busy customer gets several, up to its share of the processors.
On Linux it is stopped between steps, and ends with its node. macOS, which is for development only, can't end it like
that. There it ends when it sees that its node is gone, and one in an endless loop has to be killed by hand.

**Time is read from outside,** from the system's own count for each worker. A step that has used 5 ms gives way to
shorter ones, and at its limit the worker is killed. Counting instructions, as 0.1.0 did, costs 7 to 20% in
JavaScript (m).

**The engine** is wasmtime 48, which [gets repairs](https://docs.wasmtime.dev/stability-release.html) for 24 months;
most versions get them for two. In 0.1.0 an agent opened only with the exact version that made it, so no
security fix could reach it. From step 2 a repaired engine opens everything. A leader makes a program's start anew
before it runs the program on another engine, and one record tells the others. Each open turn runs again and is
compared. If it comes to something else, it fails and says why, and the agent goes on with its next event.

### 3.5 Calls to models and tools

A call says how often it may go out. The tool's entry gives the default: `repeat` for models, `once` for a tool that
says nothing.

| | For | If a machine dies in the middle |
|---|---|---|
| `repeat` | Models, and tools that only read | Sent again, if there is money for it. An answer that was paid for but not yet saved is paid for twice |
| `keyed` | Tools that take a key against doubles | Sent again under the same key |
| `once` | Everything else | Never sent again. The call is `unknown` until the tool's own look-up or a person settles it. If nobody has by its deadline, the code is told that nobody knows |

- **One name for life.** A call is named by its agent, the agent's birth, the turn, the step and its place in it. Each
  sending is an attempt with a number, a record and money of its own; the first one's are in the step's record. What a
  lost attempt may have cost counts as spent, because nobody can tell us better.
- **Checked again at the door.** Right before each sending, the walls, the money and a person's yes are looked at once
  more. If a right is gone by then, the call is refused, and the refusal is its answer. The tool's entry sets what is
  allowed, and code can only ask for less.
- A `once` call takes one more record, "this gateway is sending it now", before it leaves. As long as that gateway
  lives, it may still bring the answer, even to a new leader. A look-up that finds nothing counts only when that
  gateway is surely gone, since a frozen one can still send.
- **Streaming.** Pieces go from the gateway through the node to the door, 2 µs each (m), and are not saved. The
  machine that makes the call sends them to those whose people listen. A slow reader misses pieces and then gets the
  whole answer. If a call is sent again, the reader is told that it starts over.
- **One keeper for each key.** The machine that leads its owner's log paces all calls under it. When the provider says
  "too many" (429), they all wait as long as it asked for. We send a `repeat` or `keyed` call again after a 429, 503 or
  529, or if no whole answer came, each time with new money and after a longer pause, until the deadline: 10 s to
  connect, 5 minutes of silence, an hour in all. Every other answer goes to the code. We never send a `once` call
  again, so its code gets these three as well. They don't prove that nothing was done, since proxies also say 503 when
  the server behind them broke off after doing the work. "Failed" means for a `once` call that it surely never left.
- **The gateway changes nothing but the key.** The start of each request stays the same to the byte, so the provider's
  own cache of the prompt keeps working. That is worth more than our whole bill.
- **Addresses.** Private, local and cloud-internal addresses are refused, also behind a public name. The connection
  goes to the very address that was checked, on port 443 unless the tool says otherwise.
- One thread a call, as today, is enough up to some 3,000 calls a machine (e). Step 7 brings asynchronous HTTP/2: 36
  µs to open a call and at most 4.8 KiB while it waits, against 230 µs and 23.6 KiB (m, both ends on one machine).

### 3.6 Money and limits

Every boundary may have limits on money (a day, a month, in all), agents, stored bytes, open calls, steps a second and
rented computers. An agent is the smallest boundary, so it has the first five too. By default there are none. A call
counts at the agent that makes it, at the agent that made that one, and at every level above. So we can always say what
an agent cost with all its helpers, and one agent can't empty the pot of the others.

- **Money is set aside before a call leaves**, in the record of the step that asks for it. The amount is the worst
  case: the request's bytes and the longest answer allowed, at the tool's price list. The saved answer says what was
  really used, and the rest comes back. If any level has too little left, the call doesn't go out and the code gets an
  error that names the level.
- So no crash, no crowd of agents and no helper of a helper can pass a limit. A wrong price list can, and a provider
  that charges more than the worst case is reported at once.
- What adds up (money, agents, bytes) is in the log. So is the limit on steps: over it, the next step is due later
  instead of now. An agent with something to do gets a time from the innermost level that has such a limit, and asks
  the next one when that time has come. So a crowd at one level takes nothing from those outside of it, and a loop gets
  its next step after everyone who asked before. A second's steps may come at once. Open calls are counted in the
  leader's memory. With several logs, a boundary's home lends parts of all this to the others (3.10).
- A cluster that is too busy refuses new background work first, and never answers, timers, accepted messages or a
  person's "stop". Customers take turns, so one with 30% of all steps slows only itself down. The next step is for
  the client with the fewest under way, and for the one of its customers with the fewest. Among equals it is for
  whoever has waited longest. More boundaries inside bring nobody more turns.

### 3.7 Walls, people and keys

The model is the one in [boundaries.md](boundaries.md). In short:

- **Boundaries nest 16 deep.** A client, a customer, a project and a team of helpers are the same thing at different
  depths. An agent is the smallest boundary.
- **Each wall has two locks.** The outer side decides limits, tools handed in, and who outside may be reached. The
  inner side decides who inside may be reached and may write out, its own tools and keys, and whether anyone above may
  read. A message passes when both sides allow it. A new boundary is closed on both, but for the line to its maker.
- **Power only shrinks.** A boundary gets at most what its maker has. Taking something away takes it from everything
  below, and stopping a boundary stops everything in it.
- **Tools go down one wall at a time.** A boundary hands a tool that it has to a boundary inside, by its name, and each
  call goes back the whole way to where the tool is. A boundary has at most 100, and its own come before those of others.
  People can bring tools of their own only where every boundary from their own outwards allows it.
- **Programs stop at a private wall.** What an agent runs decides what happens to all that it sees. So nothing from
  around a private boundary runs in it, until its people take that very version in as a program of their own.
- **Checked every time.** Each message, call and reading passes the check. The longest takes 6.5 µs (m): may an agent
  that is 16 deep write to another that is as deep in another branch? With one log the rules are always the newest. With
  several, a machine works from copies that hold for ten seconds (3.10).

| Who | May see |
|---|---|
| An agent | Its own state, and the names it was given. It can't find out who else exists |
| The maker of an agent or a boundary | Everything in it, until a person is put in charge of it |
| A person in charge | Everything inside, except what is in a private boundary further down |
| Someone above a private boundary | Counts, sizes, times, money. May pause, limit and delete it, not read it |
| Someone with full rights on a running machine | What that machine holds and has the keys for. No design of ours can prevent that |

**People and programs** sign in with keys. A key is random, and only its hash is in the log. Whoever has it is at home
in one boundary, and has these rights there and in all that is inside, up to the next private boundary:

| Right | Allows |
|---|---|
| Read | To see what is inside |
| Write | To write to agents and answer them, and to make one to write to |
| Operate | To pause and hold, to resume, to end a turn, to say yes or no to a call, and to settle calls that nobody knows about |
| Build | To add programs and boundaries, and to delete boundaries and end agents |
| Rule | To set limits, tools, locks and people |

Nobody can give or take back a right that they don't have, or take back their own key. So someone with every right
always stays. Nobody decides about the outer side of the wall that they live behind. A boundary is shared with those
above until they put two people in charge of it. From then on it is private for good. The people inside can show it to
those above and hide it again, and whoever looks in says so with a record, which holds for an hour. For those outside,
what is behind a private wall looks as if it were not there. An agent can't hide what it made: people can't be at home
in it, and it is never private. Sign-in through a company's own directory comes with Cloud.

**Tools' keys** are sealed before they enter the log, by one key of the cluster. Each machine keeps
that key in a file apart from the data, so a stolen copy of the data opens nothing, and a restore needs the file. They
leave the node only towards the gateway of their owner, and no command shows one again. **A person's yes**: a tool can
be marked "ask first". The call then waits, with no money set aside, and the person sees the exact request and what it
can cost. The yes names the hash of both, so it can't be used for another. It is for one call, with as many sendings as
its tool allows, and for as long as the person says; then someone is asked again. A no is the call's answer. Either
takes the right to operate. **Every change** to a rule is a record with who, when and what.

### 3.8 Hands: computers and browsers outside (step 8)

A tool that answers a request is a call, and needs nothing more. A computer costs money by the second, keeps files,
and goes on costing when nobody looks. So the kernel keeps a row of about 300 bytes for each one: its name, vendor,
price, state, and until when it is paid. The agent asks for `start`, `run`, `put`, `get`, `sleep` and `end`. A small
driver for each vendor turns that into the vendor's own requests, so an agent can change vendors without changing its
code.

1. The row is saved before the vendor is asked. The computer's name is derived from a secret of the boundary, the
   agent, and a count, so after a crash we can ask the vendor whether that name exists, and there is only ever one.
   Both of the first two vendors can answer that.
2. Money is set aside for 15 minutes and renewed every 5, by the node, without waking the agent. At a limit the
   computer is put to sleep, and later ended.
3. A vendor that can is told to stop the computer by itself when the paid time runs out. If our whole cluster
   vanished, a forgotten one would cost 15 minutes, $0.04 at [E2B's price](https://e2b.dev/pricing).
4. Every 10 minutes the node compares the vendor's list with its rows. A computer with our mark and no row is put to
   sleep, and ended after a day. If the vendor doesn't answer, nothing is ended.
5. A command carries a key, so it isn't run twice, and its output can be picked up later from where one was.
6. A computer sleeps between turns. If every tenth of a million agents has one, that is $120,900 a month instead of
   $12.1 million (e).

The row belongs to the partition and outlives the agent: the computer is only gone when the vendor says so. The first
two drivers are [OpenShell](https://github.com/NVIDIA/OpenShell), which is free and runs on your own machine, Linux or
Mac, and E2B, which is paid. Until step 8 a vendor can be used as a plain tool, without this safety net.

### 3.9 Programs that run elsewhere: the exit (step 5)

The Claude Agent SDK starts a program of its own, most Python frameworks need native parts, and some people won't move
their agent. For them the kernel is an address:

- The program uses `https://your-cluster/out/anthropic` as its model's address, and a token that stands for one agent.
  That agent has a name, a boundary and limits like any other, but no code.
- The real key never reaches the program. Money, walls, pacing and history work as for agents inside. The boundary's
  tools are offered as one MCP server.
- If the program names its run and numbers its requests, a number that was answered before gets the saved answer. So a
  program that crashes and starts over doesn't pay twice.

It doesn't get the promise that nothing happens twice, since its own steps aren't in our log. Running such programs
for people, with an inbox and a wake-up, comes after step 8, because a rented computer is where they will run.

### 3.10 Growing and shrinking (steps 10 and 12)

**Logs stay where they are, and partitions move between them.** A log keeps its three machines for its whole life, so
Raft never has to change its members. A machine with 8 processors leads four logs, or two in a cluster of three. A new
machine brings new logs, which are handed partitions; one that leaves hands its partitions away. When a machine dies,
four others take over a quarter of its load each and go from 60 to 75% busy (e). All logs of a machine share one file
and one disk write.

A partition is about 1 GB. It is cut in two when it passes 2 GB or an eighth of a machine's load, and joined again
after ten calm minutes. A family is never cut. **Handing one over** from log A to log B takes six records:

| | In | Record | If a machine dies after it |
|---|---|---|---|
| 1 | A | `Begin`: the partition shall go to B, and isn't cut or joined until 6 | A serves; its next leader goes on or gives up |
| 2 | B | `Expect`: under a ticket number that is never used again. B loads files and code | A serves |
| 3 | A | `Root`: the partition's files. Repeated until less than 256 KB is newer | A serves |
| 4 | A | `Close`: the last root, A's last record for the partition, and a hash of the rest | Nobody serves until A and B have leaders: 2.4 s |
| 5 | B | `Open`: the ticket is used up; the rest, the open calls and the rules in force come along | B serves, and A asks B until it knows |
| 6 | A | `Done`: A forgets the partition and sends late callers to B | Nothing |

Between 4 and 5 the partition stands still for about 6 ms, 33 ms at the 99th percentile (e). Open calls stay in their
gateways. A model of these six records went through 11 million states with lost, repeated and late messages and
crashes, and never found two owners or none. It took Raft for granted and left out calls, money, keys and rules, so
step 10 begins by adding them.

**Who decides.** At first a person: `colossal machines add`. Later a controller, a small state machine in one of the
logs, works towards what was wished for ("30 machines", "never more than $9,000 a month"). It holds wishes and the
logs hold the truth, so nothing an agent needs ever waits for it. A machine that has been silent for 60 seconds, or 5
minutes without a bucket, loses its partitions to others.

**How fast.** With a bucket, a cluster grows from 3 to 30 machines in about 10 s once the machines are up (e), because
only the newest records have to move. Without one, a million agents mean copying 105 GB, 6 to 9 minutes (e).

**The ten-second promise.** A boundary's rules live in its home partition, and other machines work from copies that
are good for ten seconds, counted from when they asked. The home tells everyone at once when something changes. When a
right is taken away, the home says "closed" once every holder has confirmed or its ten seconds are over, so a wall
closes in time even if a machine can't be reached. Before it renews a copy, the home asks its majority again whether
it still leads.

**Messages between logs** are numbered by the pair of agents. The sender keeps each until the receiver's log has saved
it, and the receiver drops a number it has seen, so each arrives once and in order.

**One rule for everything that ends.** Whoever says "nobody needs this any more" about a ticket, a file, a promise or
a computer must be a leader whose majority has just confirmed it. A former leader that doesn't know yet would
otherwise throw away what others use.

### 3.11 Files in object storage (steps 9 and 12)

- **The log** is uploaded as it grows, every 8 MB or 10 s. Being 30 s behind raises an alarm.
- **The state** is written as packs: files that never change, with rows in order, chunks of 64 KB and an index of 32
  bytes an agent. A pack holds what changed since the last one, every 8 MB or 5 minutes. A **root** lists a
  partition's packs with their hashes and the place in the log they stand for, and is itself a record in the log.
- **Machines may add files, never change or delete them.** One job, with rights of its own, deletes what no root
  lists, only after a week, and never while a partition is moving. An attacker on a machine can't destroy the backup.
- From step 9 this is the backup, and the machines' disks stay the main copy. From step 12 it is the main copy and the
  disks are a cache, so a million sleeping agents cost $1.50 a month (e), and a cluster can shrink. A sleeping agent
  then wakes with one read more: 30 ms, 100 at the 99th percentile (e).
- It needs a store that can write a file only if it isn't there yet:
  [S3](https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-writes.html), or a free one such as
  [SeaweedFS](https://github.com/seaweedfs/seaweedfs/wiki/S3-Conditional-Operations), which we still have to test.

### 3.12 Running it

- **Install.** On a laptop, `colossal dev`. On three machines, `colossal init` on the first, `colossal join TOKEN` on
  the others, and `colossal doctor`, which checks disks, clocks, ports, swap and the lock on workers.
- **One interface**, HTTP with JSON, for the command line, for Cloud and for everyone else. Every change carries an
  id, so it can be sent twice, and can be tried without effect. `colossal apply FILE` never deletes what the file
  leaves out.
- **Upgrade** one machine at a time: hand over the lead, stop, start, catch up; 5 to 30 s each (e). A machine that is
  asked to stop begins nothing new, and waits up to 20 s for the calls that it has. A new release first works
  by the old rules. A record switches the new ones on after every machine has run it for a healthy day, and until then
  you can go back. After a security fix nothing goes back by itself.
- **A program's new version** starts with each agent's next turn. The old one is kept for 14 days, for open turns and
  to go back to. A turn that is open for longer ends at its next event, which begins the next turn.
- **Watch** seven numbers: partitions that answer within 10 s, message to step (99th percentile under 10 ms), time to
  save (under 4 ms), agents held, days until the disk is full, hours since the last proven restore (under 26), seconds
  the upload is behind (under 30). They carry no names of customers.
- **Ask.** `colossal why AGENT` says what it waits for and what was refused. `stuck` lists what needs a person,
  `calls` settles unknown ones, `replay` runs history again.
- **Back up.** In the first release, stop one of the three machines, copy what it keeps with `colossal backup`, which
  also checks the copy, and start it again. `colossal check` reads it again wherever it is. A copy that was cut
  short or lost a file on its way is refused. From step 9 it happens by itself, and every night some partitions are
  rebuilt from the bucket on another machine and their hashes compared. A restore cuts all logs at one moment and uses
  today's rules and limits, not the old ones. `colossal restore` puts a backup into the machines of a new cluster, once
  the old ones are off for good. They have other certificates, so an old one that wakes up can't take part. The first
  record of the new cluster pauses everything and makes `once` calls that were out `unknown`, also those that no gateway
  had yet. What was done after the backup isn't in it, so everything stands still until a person has compared the calls
  with the tools' own lists and resumes the outermost boundary.

## 4. One agent's life

A travel company runs agents for its customers. `trip-1041` belongs to one of them, is written with the AI SDK, and
plans and books one journey. Saving a record takes 1.4 to 1.9 ms each time (m). Bytes are for one copy (e).

| | What happens | What is written | Time | If the machine dies right then |
|---|---|---|---|---|
| 1 | **It is made**, with a first message | One record: name, program, limits, message. 0.8 KB | 3 ms for the caller (e) | Not saved yet: the caller asks again under the same request id and gets one agent. Saved: it goes on elsewhere |
| 2 | **First step.** A worker starts, the code runs to its first model call | Effects, the first request squeezed, $0.05 set aside. 6 KB | 10 ms from message to call (e) | Before the record: nobody saw anything, the step runs again. After it: the new leader sends the call |
| 3 | **The model thinks.** Pieces of the answer appear on the screen | Nothing. The open call is a few KB in the gateway | 4 to 60 s | The call is made again and about 12,500 tokens are paid twice. The screen says it starts over |
| 4 | **The answer is in** | Answer and true cost. 1 KB | 2 ms | It is never asked again |
| 5 | **It calls a tool**, a search. The turn runs again to this point, then asks | The request, 0.35 KB. Later the answer, 4.3 KB, and the next model request, 0.85 KB | 16 ms to run again at the tenth answer, 2.1 from step 6 on (m) | The search is sent again; it only reads |
| 6 | **It asks a person**: "May I book this for $840?" | The question, the request's hash, a deadline. 0.4 KB | Three days | Nothing to lose. There is no process and no memory, only 50 KB of state and 32 KB of open turn on three disks. The deadline is a row |
| 7 | **The yes comes** | Who, when, which hash. 0.3 KB | 1.93 ms for a worker, 16 to run again (m); 30 in all (e) | The yes is saved, or the person sees that it isn't. Pressing twice counts once |
| 8 | **It books**, a `once` call | "Gateway 7 is sending it now", 0.2 KB. Then the answer, 1 KB | The supplier's | Between the two: it may have been booked. The call is `unknown`, is never sent again, and is settled by the supplier's look-up or a person |
| 9 | **It uses a computer outside** to fill in a form | The computer's row, 0.3 KB, before the vendor is asked. 0.3 KB a command, and its output | The vendor's | The new leader asks the vendor for the name and finds it or starts it. There is one |
| 10 | **It starts a helper behind a new wall**, for a hotel's private data | Boundary, locks, limits, helper and message in one record. 0.9 KB | 2 ms | All of it exists or none |
| 11 | **It moves to another machine** with its partition | Six records, 1 KB, and at most 256 KB for the whole partition | 6 ms standing still, 33 at the 99th percentile (e) | One owner at every point (3.10) |
| 12 | **Its machine dies** | Nothing | 2.0 to 2.4 s (m) | An open model call is made again, an open `once` call becomes `unknown` |
| 13 | **We bring out an upgrade** | The lead is handed over first | 5 to 30 s a machine (e) | The open turn keeps its code, runs again on the new engine, and is compared |
| 14 | **Its own code gets a new version** | One record for the version, whatever number of agents run it | Next turn | The open turn ends on the old version |
| 15 | **It ends** | The result. 0.2 KB and up | 2 ms | The ending goes on from the record: open calls are cancelled, helpers end, and the vendor is told to end the computer until it says it has. State and result are deleted after 7 days |

A round of model and tool writes 6.4 KB, so a job of 20 rounds leaves 128 KB in the log, where whole requests would
have left over 2 MB (e).

## 5. The sums

**What we assume.** One agent in a hundred is busy. A busy one takes a step every 4 seconds, and every second step
sends a model a request of 50 KB. A step adds 4 KB of new data. An agent's state is 50 KB. Real loads will differ,
most of all in the time that customers' code takes.

**What a step costs.** We take the measured time and multiply it by 1.5, because on a full machine two virtual
processors share a core (assumed). Then we add 0.3 ms of our own (e): the node's loop 0.07, following two other copies
0.045, requests 0.02, streaming 0.08, disks and uploads 0.05, pipes 0.035.

**When a cluster is full.** After it loses a machine, or a whole zone at a billion agents, the machines that are left
use at most 90% of their processors and network, and 75% of their memory for open turns. We count in AWS machines with
4 processors and 16 GB (m6id.xlarge, $173 a month), and at a billion with 8 and 32 GB (m6id.2xlarge, $346). An
example: LangGraph at a million takes 2,500 steps of 7.7 ms, which is 19.3 processors, and 10,000 open turns of 6.3
MiB, which is 61.5 GiB. Six machines offer 21.6 processors and 72 GiB, and a seventh may die.

| How the agents are written | Step alone (m) | On a full machine | Open turn (m) | Processors for a million | Machines for a million | Machines for a billion | Decided there by |
|---|---|---|---|---|---|---|---|
| By hand, over named state | 0.19 ms | 0.6 ms | nothing | 1.5 | 3, $520 | 655, $227,000 | network |
| By hand, with `await` | 0.45 ms | 1.0 ms | 1.2 MiB | 2.5 | 3, $520 | 732, $253,000 | memory |
| Vercel AI SDK | 2.0 ms | 3.3 ms | 3.2 MiB | 8.3 | 4, $692 | 1,953, $676,000 | memory |
| Anthropic SDK | 1.6 ms | 2.7 ms | 5.2 MiB | 6.6 | 6, $1,038 | 3,143, $1,088,000 | memory |
| LangGraph.js | 5.0 ms | 7.7 ms | 6.3 MiB | 19.3 | 7, $1,211 | 4,025, $1,393,000 | processor |
| OpenAI Agents SDK | 8.5 ms | 13.1 ms | 9.8 MiB | 32.6 | 11, $1,903 | 6,797, $2,352,000 | processor |

This is with programs left in place (step 6). In the first release they run again at each answer. Then a leader with
two processors carries about 720 busy agents written by hand, 140 on the Anthropic SDK, 125 on the AI SDK, 47 on
LangGraph and 35 on the OpenAI Agents SDK (e).

| A month | Small team | A million | A billion |
|---|---|---|---|
| Agents, and busy ones | 10,000, 100 | 1 million, 10,000 | 1 billion, 10 million |
| Steps a second, and records | 25, 56 | 2,500, 5,600 | 2.5 million, 5.6 million |
| New data, one copy | 0.1 MB/s | 10 MB/s | 10 GB/s |
| Machines, by hand with `await` | 3 of 2 processors and 8 GB, $261 | 3, $520 | 732, $253,000 |
| Copies to two other zones, $0.02 a GB | 0.5 TB, $11 | 53 TB, $1,051 | 53 PB, $1,051,000 |
| Bucket: 7 days of log | 60 GB, $1 | 6 TB, $139 | 6 PB, $139,000 |
| Bucket: state, with 30% not yet cleaned up | 0.7 GB, under $1 | 65 GB, $1.50 | 65 TB, $1,500 |
| Bucket: requests to it | $3 | $51 | $51,000 |
| **Sum** | **$276** | **$1,760** | **$1.5 million** |
| An agent | 2.8 cents | 0.18 cents | 0.15 cents |
| Traffic out to the models, not in the sum | 1.6 TB, $148 | 164 TB, $12,000 | 164 PB, $8.2 million |
| Tokens at $0.10 a million, not in the sum | $41,000 | $4.1 million | $4.1 billion |
| The same with 92% from the provider's cache (e) | $8,000 | $0.8 million | $0.8 billion |

Copies between zones are two thirds of our bill at size. With all three machines in one zone they cost nothing, but
then that zone's failure stops the cluster. Squeezing records before they are copied made text and source code 2.3
times smaller (m, Mac), which would take $671,000 off the billion; the record has the flag for it from the first day.
At a billion, each of the 730 machines runs 3,425 steps a second, holds 13,700 open calls, sends 86 MB/s to models and
30 MB/s of copies, and uses 210 of its 390 MB/s of network, 314 when a zone is gone (e).

**A burst.** 100,000 agents are woken within 10 seconds in the cluster for a million. By hand that takes some 100
seconds of processor time and with the AI SDK 500 (e). Beside their normal load, the three machines for agents by hand
have 9.5 processors free and the four for the AI SDK 7.7, so the last agent starts after 11 or 65 seconds. Nothing is
refused, since the messages wait in the log.

**One hot agent** with 1,000 messages a second gets up to 256 of them in one step, so it takes four steps a second.
**One long job** of 2,000 steps a day with a conversation of 5 MB is many turns over one list. A step reads the part
of the list it needs, and each request is saved as what is new.

**Against Agent Substrate**, the closest thing there is ([source](https://github.com/agent-substrate/substrate),
version 1.0 since November 2026). It runs each agent in a sandbox of its own and freezes it when it is idle.

| | Colossal, first release if no step is named | Substrate | Better |
|---|---|---|---|
| What runs | TypeScript inside, everything else through the exit | Any Linux program, unchanged | Substrate |
| An agent that waits for a model | Rows on a disk | Its sandbox stays awake: 40 to 95 MB with gVisor in its own light test, [128 MiB or more](https://github.com/agent-substrate/substrate/blob/main/docs/reference/sandbox-classes.md) as a small virtual machine. Asleep, [its connections are closed](https://github.com/agent-substrate/substrate/blob/main/docs/guides/egress-traffic.md) | Colossal |
| Machines for 100 busy agents (e) | Three for $261, by hand, on the Anthropic SDK or the AI SDK | One or two for $346 to $692, at 40 to 256 MB an agent, and those for Kubernetes and PostgreSQL | Colossal |
| Machines for 10,000 busy agents (e) | 3 to 11, $520 to $1,903 (steps 6 and 10) | 16 to 104, $5,500 to $36,000 | Colossal, 3 to 69 times |
| An idle agent | 50 KB | [40 to 95 MB](https://github.com/agent-substrate/substrate/blob/main/docs/guides/benchmarking.md) in its light test, more in the full one | Colossal, 800 to 1,900 times |
| Waking up | 2 ms, and 2 to 52 to run the turn again at its tenth answer (m) | Under 500 ms, over 500 a second (its README) | Colossal |
| A machine dies | Nothing saved is lost, on again after 2.4 s (m) | Back to the [last snapshot](https://github.com/agent-substrate/substrate/blob/main/docs/reference/api-guide.md) | Colossal |
| A tool called twice | Not if it is marked `once` | Left to the agent | Colossal |
| Limits on money | Hard, at every level | None that we found; [quotas on calls, memory and traffic](https://github.com/agent-substrate/substrate/blob/main/docs/security/security.md) are planned | Colossal |
| Walls | Nested, private from above | [One flat level](https://github.com/agent-substrate/substrate/blob/main/docs/reference/resource-model.md) | Colossal |
| The wall around hostile code | A locked process | gVisor or a small virtual machine | Substrate |
| Growing and shrinking | Not before step 10 | Now, through Kubernetes | Substrate |
| What it needs | Three machines | [Kubernetes, PostgreSQL and a bucket](https://github.com/agent-substrate/substrate/blob/main/docs/guides/operator-install.md) | Colossal |
| Rights of an agent on storage | By tool | By agent | Substrate |
| People behind it | One developer, no users yet | 19 maintainers, and users | Substrate |

The comparison isn't quite fair to them: for that memory their agent has a whole Linux to itself, and ours has a
JavaScript program. Whoever needs a Linux for each agent all day should use theirs, or rent one through us.

## 6. What can go wrong

| What breaks | What happens | What it costs |
|---|---|---|
| A worker | The step runs once more in a new one, then the agent is held (3.1) | Nothing saved |
| A gateway, or the node's program | Started again. `repeat` and `keyed` calls go out again, `once` calls become `unknown` | Answers that weren't saved yet, paid for twice |
| One machine, one zone, or the network to it | The other two go on after 2.0 to 2.4 s (m). The side with one machine stops answering | The same: at a million agents up to 3,333 model calls, $4 to $167 |
| One disk | The machine gets everything from the others once it has an empty one (3.3). An older copy of the disk must never come back: it has forgotten promises, and nobody can notice | Nothing |
| Two machines of three | Everything stands still and nothing is accepted. It goes on when one is back | Time. If both disks are gone too, an operator may go on from a backup of the third, which can lack the newest records |
| All three disks | Restore from the backup | First release: all since the last copy. From step 9: 10 to 30 s |
| A disk that lies | The checksum notices. That copy is thrown away and fetched from the others | Nothing |
| A disk that fills up | History shrinks first, from 85% on. At 90% another machine leads. If most are that full, new messages are refused, and steps and calls wait; answers, timers and "stop" still go through. Deleting agents makes room again | Refused messages |
| A wrong clock | Time in a log never goes back, and promises are timed by what has passed, not by the date | Timers that are off by as much as the clock |
| A model provider | Paced and tried again until the deadline; then the code gets the error | Time |
| The bucket | Until step 12 only the backup falls behind. After it, sleeping agents can't wake, the others go on, and the log waits on disk | Waiting |
| A turn that asks for something else the second time | Held, with both requests shown | That turn, if you end it |
| A bad version of an agent | Three failed turns in a row hold it. Go back with one command, and put the held ones back | The time in between |
| A bad release of ours | It runs by the old rules for a day, so you can go back | Nothing saved |
| Somebody destroys a key | It is really destroyed only after 7 days | Before that nothing, after that all it sealed |

**If somebody turns hostile**

| Who | Can | Can't |
|---|---|---|
| An agent, by its code or by something it read | Use its tools as far as its money and limits go, lie to its helpers and its maker | Call an address without a tool, see a key, find or read another agent, pass a limit |
| An agent that breaks out of the engine | Run anything inside its own worker, and read the agents of its own boundary there | Open a file or a connection, or see another boundary. That takes a second hole, in Linux, through 15 to 20 system calls |
| A customer who floods us | Fill its own share, a quarter of an inbox, its own limits | Push others aside |
| Whoever controls a machine | Read and falsify what that machine leads or stores: with three machines everything, at a billion 12 of 2,920 logs | Delete the backup, or speak for a log that it isn't part of |
| A model or a tool | Read what we send it, answer with text that misleads, or never answer | See other tools' keys, or send more than 8 MB. Money limits and "ask first" bound what a misled agent can do |
| A vendor of computers | See and change everything on the computers we rent there | See keys, unless an agent puts them there, or cost more than 15 unpaid minutes |
| Whoever steals a backup | See sizes and times | Read it, from step 9 on: it is sealed. Copies made by hand before that are plain files, except for tools' keys |
| Someone above a private boundary | Pause, limit or delete it, see counts and money | Read it through any interface of ours |

We don't protect against someone with full rights on a running machine, against a hole in Linux that those few system
calls can reach, or against a leading machine that lies to its own followers. Raft assumes that machines break, not
that they cheat. Reading another process through the processor's side effects is made harder by one customer a worker
and a flush between them, not impossible. Nobody outside has tested any of this yet.

## 7. The decisions

Drafts of seven parts came before this document. Where two of them disagreed, the reason says which one was right.

| Question | The options and what they cost | Pick | Why | What would change it |
|---|---|---|---|---|
| What is an agent to the kernel? | a: steps over named state, 0.19 ms, and no framework works. b: that, and turns that stay open and run again from saved answers, 0.5 to 8.5 ms. c: a frozen program each, 40 to 95 MB asleep and 16 to 104 machines for 10,000 busy | b | Four frameworks run unchanged at 0.5 to 8.5 ms a step (m), and an agent written by hand still gets a | Step 1: two of five agents written by strangers need rewriting. Then a, and the exit for the rest |
| Is the program's memory kept while a turn waits? | a: no, 5 to 108 machines at a million just to run again. b: in its worker for 60 s, 1 to 11 MiB a turn. c: in the node, 3 GB/s through one thread. d: in the log, $2,700 a month at a million | a in the first release, b from step 6 | Three drafts wanted it at once. The one on running a cluster wanted it out at first and is right: a small team's 100 busy agents need 0.3 processors without it by hand and 1.3 to 1.4 on the Anthropic SDK and the AI SDK (e), and every wake-up proves the path we need after a crash | A first user with more than 35 busy agents on the OpenAI Agents SDK or 47 on LangGraph |
| How long may a turn get? | No limit: one agent could take a whole processor. By answers: 70 or 300, unfair either way. By the time to run it again | 1 s, at most 10 | It is what hurts, and the node knows it | A saved image of the memory every so many answers |
| When do a turn's writes count? | At once: a failed turn leaves half of them, and a turn that runs again reads other values. At the end: a turn that is ended loses them | At the end | Rule 4 of 3.1 needs the state to stand still | Agents that must show others half-done work; then a separate "write now" |
| May code name addresses? | Never: no framework works. Always: anything can be sent anywhere. Only if a tool covers it | The last | Existing code runs, and the list of tools stays the only way out | Tools whose address changes with each call |
| Which JavaScript engine? | V8: faster, but makes machine code while running, which the lock would have to allow. QuickJS in WebAssembly: slower, starts in 0.2 to 9 ms (m), repeats to the byte (m) | QuickJS | Agents wait more than they compute | Agents whose own code often takes over 50 ms a step |
| When is something saved? | One disk: a dead machine loses it. Two of three: 1.4 to 1.9 ms (m). A bucket for each step: $33 million a month at a billion | Two of three | 2 ms in a step every 4 s, with no service of others in the way | Disks shared by two zones, if every cloud had them; [AWS does](https://docs.aws.amazon.com/ebs/latest/userguide/ebs-multi-az-volumes.html), at twice the price |
| May a call leave before its step is saved? | Yes: 2 ms gained, but a crash forgets money already spent | No | Promise 1 comes before speed | Agents for which 2 ms matter, such as a voice on the phone |
| Where does the state live? | On three machines: simple, but a cluster can't shrink below its sleepers. In a bucket, disks as cache: $1,500 a month at a billion, one read more to wake | Machines first, bucket from step 12 | One new thing at a time, and the files prove themselves as backups first | Cold reads over 300 ms at the 99th percentile |
| How many logs at first? | One: exact limits and walls, one machine runs all steps. Several, as in 0.1.0: more processors, and limits need lending | One | It carries five times a million agents' records (m, e) | A first user who needs more than one machine's processors |
| How is it spread later? | A log for each partition: 50,000 groups, $65,700 a month in uploads. A log for each machine: a dead one's whole load falls on one heir, 120%. Four lasting logs a machine, partitions handed over: six records we have to prove | Four logs | Few logs, no changes of members, and moving is quick | A fault in the six records that simulation finds and we can't close |
| How do other machines learn the rules? | Ask the home each time: 1 ms and a queue there. Signed passes: can't be taken back. Copies that hold ten seconds | Copies, from step 10 | Closing a wall has a known end | Someone who needs it closed sooner; a shorter promise costs more messages |
| How long does a worker live? | One step: 1,500 to 1,800 machines at a billion instead of 730. For one boundary, 30 s idle. For everyone: no wall | One boundary | Same wall for a fifth of the time (m) | A waiting worker over 1 MiB, or a start over 2 ms |
| Fork, or a new program? | Fork: 1.58 ms, copies the parent's memory, needs `unsafe`. New: 1.93 ms (m) | New | It inherits nothing | A start over 2 ms |
| A step kills its worker twice | Stop the machine, as in 0.1.0: one customer stops all. Drop the event: loses it. Hold the agent | Hold it | Nothing is lost, and only the guilty stops | Agents held for faults of ours |
| Programs that run elsewhere | Not at first. The exit only. Running them too | The exit, in the first release | The draft on hands put all of it last. That would shut out Python and the Claude Agent SDK, and the exit is only the door and the gateway we need anyway | Nobody uses it |
| Any Linux program on our machines? | Yes: 40 to 256 MB each while awake, and a wall like gVisor's to keep up. No: rent it | No | One developer can't keep such a wall, and vendors sell it | Clients who ask for it and can't rent |
| How is a rented computer held? | As a call that stays open after the agent's turn. As a row of its own | A row | The agents draft wanted no new object. But a call ends with its agent, can't set money aside by the second, and isn't there to answer when the sweep asks whose computer this is | Vendors that all end a computer by themselves and charge nothing while it sleeps |
| How is a request saved? | Whole: $6.6 million a month in copies at a billion. Only its hash: can't be sent again. What is new: 0.4 to 1.3 KB (m) | What is new | The log already holds the rest | Providers that keep the conversation reliably |
| Are streamed pieces saved? | Yes: twelve times the records. No: a viewer may see an answer start over | No | The whole answer is saved | A client who must prove what was on the screen |
| What is sealed, and with whose key? | Nothing: a stolen disk is readable. A key service asked in every step: a second system that must always answer. Our own keys, one for each boundary: a few µs a step (e) | Tools' keys at once, backups from step 9, each boundary's text from step 11 | Destroying one key then deletes a boundary everywhere, backups too | A client who has to hold the key himself |
| Which wasmtime? | Newest: 7% faster, repairs for two months. 48: repairs for 24 | 48 | A security fix must not force an upgrade | The next one with 24 months |
| How is a step's time limited? | Counting instructions: 7 to 20% (m). Reading the processor time from outside: exact to a few ms | From outside | A limit of 150 ms doesn't need more | A system that can't tell a process's time |
| Who runs the cluster? | Kubernetes: a second system to know and to secure. Commands, later our own controller | The latter | Three machines must be enough | Nothing; a chart for those who have Kubernetes comes later |

**Left out until someone needs it twice:** agents that wake on conditions, SQL over state, copies of a running agent,
providers' own conversation threads, filters on prompts, several regions, moving a boundary to another parent, gRPC, a
store for vectors, and marking a turn that has read text from outside. The last one is a [known good
rule](https://ai.meta.com/blog/practical-ai-agent-security/); "ask first" covers the worst of it until then.

## 8. What we took from 0.1.0

Release 0.1.0 had about 28,700 lines with its tests. What was hard to get right in it stayed: saving, copying and
replaying. What changed is what an agent is, and who shares a machine. The modules in this table are those of its
[tag](https://github.com/shamsu07/colossal/tree/v0.1.0).

| Module | What was to become of it |
|---|---|
| `journal`, `replica`, `child`, `node::writer`, `node::transfer` | Stay. One file for all logs, tested by cutting the power; Raft with its loop, elections and copies |
| `journal::offline`, `maintenance`, `runtime::replay` | Stay, and become the start of backup and `colossal replay` |
| `tests/runtime/simulation.rs` | Stays, and gets walls, money, computers and the six records to check |
| `record` | Its framing stays. The records get the fields of 3.3, once and for good |
| `agent` | From one conversation with at most 63 waits to named state, turns and 1,000 waits. The engine's version leaves an agent's identity |
| `agent::history` | Its idea stays: a request is saved as what it adds. The second half is new |
| `store` | From one saved blob for each agent to rows. An idle agent's 371 bytes of memory (m) become none |
| `runtime` and its parts, `node::claims` | Same shape: admit, step, apply, claim. New rules for turns, money and walls |
| `worker`, `worker::queue`, `sandbox` | One boundary a process, where it was one tenant, with holding instead of stopping, an allow list, and time read from outside |
| `worker::guest` | New step interface, wasmtime 48, code compiled once and loaded in 0.3 ms (m). Counting instructions goes |
| `gateway` | Tools with addresses instead of any https address; money; later asynchronous, with the dialer apart |
| `partition`, `partition::channels` | From a hash over at most 16 groups to ranges of ids. Messages are numbered by pairs of agents, and are needed between logs only from step 10 |
| `node::server`, `node::wire`, `node::auth`, `node::client` | TLS with pinned keys stays between machines, with versions. People get HTTP through the door. A machine may only send messages for agents it leads |
| Moving leaders back every 30 seconds | Goes. It made 34 of 383 streamed calls go out twice (m) |

## 9. The build order

Each step ends with something that runs and a test that can fail. The first one tests the assumption that would hurt
most if it were wrong: that a program with an `await` in the middle can be thrown away and run again.

| Step | What works after it | How we prove it | What would stop us |
|---|---|---|---|
| **1. The turn holds** | A test rig for frameworks, and the rules of 3.1, 3.5 and 3.6 as code without a disk or a network | Four frameworks and five agents written by strangers. 1,000 turns of 40 answers each, the program thrown away at every wait, 2 and 20 calls open, answered in random order; Linux and Mac, wasmtime 48 and 51. A made-up provider that can act, charge and lose its answer, with each rule taken out once to see the test fail | A framework whose second request differs goes to the exit. If two of the five strangers' agents need more than 20 changed lines, `await` goes, and by hand and the exit stay |
| **2. A bad agent stops only itself** | Holding and resuming, wasmtime 48, code compiled once, the allow list, messages taken only from the machine that leads the sender | Agents that loop, eat memory and crash the engine, next to good ones, 1,000 times | A new worker over 2 ms, or over 1 MiB each with 2,000 of them |
| **3. The new record** | Ids, records, rows, named state, turns, timers, 1,000 waits. A million sleeping agents on a laptop's disk with nothing in memory | 1,000 simulated runs with power cuts, and the load test | One step lost or done twice. Over 10% fewer than 35,200 small messages a second |
| **4. TypeScript** | `colossal dev`, the adapter, two model providers, MCP tools: the agent of 3.2 on a laptop | The rig of step 1 inside the tree, and real models | An answer over 50 ms later than the same code in Node |
| **5. Door, walls, money, exit** | **Release 0.2.0**, on a laptop or three machines | 10,000 random sets of walls and limits, with 1,000 agents asking at once and machines dying | One message through a closed lock, one cent over a limit, or over 0.3 ms for the door at the median |
| **6. Programs stay in place** | The table in section 5 instead of the line below it | The rig, with memory lost at random moments; a load test with the AI SDK | Less than five times cheaper than running again |
| **7. Calls outlive the node** | Upgrades without cutting off answers; starter, dialer, HTTP/2 | 10,000 calls through 100 restarts | One `once` call sent twice, or one answer in 1,000 cut off |
| **8. Hands** | Computers at OpenShell and E2B, paid by the second | A test every driver has to pass, and 10,000 simulated runs with a vendor that lies, stalls and forgets | Two computers for one name, or one forgotten for over 30 minutes |
| **9. Backup by itself** | Log and packs in a folder or bucket, proven every night | A cluster rebuilt from the bucket while the old one runs | One row's hash that differs. Over 30 s behind under the million's load |
| **10. Machines come and go** | Several logs, the six records, copies of rules, lending. From 3 to 10 machines and back under load | Simulation first, with calls, money, keys and rules in it, then real machines | Two owners or none. Over 100 ms standing still at the 99th percentile. Over 5 s until normal after a death |
| **11. A key for each boundary** | Destroying a key deletes everything it sealed, in backups too | Reading disks and buckets without the key | Over 5% of a step's time |
| **12. State in the bucket** | Partitions cut and joined by load, a cluster that shrinks, sleepers for $1.50 a million | A billion rows, most of them asleep | A sleeper that answers later than 300 ms at the 99th percentile. One file deleted that a root lists |

Later, in no fixed order: Python inside, a saved image for very long turns, running outside programs for people,
upgrades that happen by themselves, a chart for Kubernetes, a second region.

## 10. What isn't known yet

**Not known yet**

- How long customers' own code takes. Our loads assume 1 ms a step, a guess; section 5 uses measured frameworks.
- How we do on more than two processors, on fast local disks, and with real providers' limits on open connections.
- Our two factors: 1.5 for a full machine and 0.3 ms for ourselves. Both could be off by half.
- What Python costs inside, in memory and at the start.
- How fast buckets answer our reads, and whether the free stores keep the promise "only if it isn't there yet".
- Whether the lock on workers holds. Nobody outside has tried to break it.
- Whether people want this. It has no users yet.

**Decided**

- Release 0.2.0 can't open agents made with 0.1.0, and runs only those in JavaScript and TypeScript.
- Two exceptions to our own rules: asynchronous Rust in the gateway, and one very small crate with an `unsafe` function
  that loads compiled code.
- The first release runs TypeScript inside, and everything else goes through the exit.

**Still open, each to be answered before the step that needs it**

- May a cluster of more than about ten machines need an object store? We lean to yes: S3, or a free one after we tested
  it.
- Should the lock on workers, the dialer and the sealing be libraries of their own under Apache-2.0? We lean to yes, so
  that others use and test them.
- When can we say in public that a wall closes within ten seconds? After the simulation of step 10, not before.
