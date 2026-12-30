# Measurements

What the current build does, how to measure it again, and what the numbers can't tell you. Older
results are in this file's git history.

Release 0.1.0 had another kernel over the same log, and is here only where something is compared with it. The
[measurements at its tag](https://github.com/shamsu07/colossal/blob/v0.1.0/docs/measurements.md) have the rest, and what
was tried for the log and not kept.

All of it was measured in December 2026. The [cloud numbers](#three-machines-on-aws) come from four
AWS machines, and the rest from one Apple M5 Pro with 15 cores and 24 GiB, running macOS 27 and
Rust 1.98.1. **The Mac's numbers say nothing about bare metal or the cloud.**

## Commit latency

We aim for commits within 1.5 ms at p50 and 4 ms at p99 in the cloud, and within 100 µs and
250 µs on bare metal, at light and at heavy load. Heavy means 64 clients that each send again as soon
as they are answered.

### 0.1.0 on three machines

Commit `3fd5b87` on 22 December 2026, shortly before the release of 0.1.0. Each client sends one event at a time and
waits until it commits. An agent is a small program in Rust that handles its event in one step. Three nodes, on one
partition or eight, and a separate client, each an `m7i-flex.large` (2 vCPUs, 8 GiB) on hardware of its own in
`ap-south-1a`, with a 40 GB gp3 volume at its default 3,000 writes a second. Ubuntu 24.04, kernel 7.0.0-1021-aws, ext4
with `lazytime`, mutual TLS. A ping between them takes 0.23–0.39 ms. Each cell gives three trials of five seconds.

| Partitions | Clients | p50 | p99 | Commits/s |
|---:|---:|---:|---:|---:|
| 1 | 1 | 1.35–1.36 ms | 1.88–1.97 ms | 722–728 |
| 1 | 4 | 1.34–1.35 ms | 1.88–1.96 ms | 2,880–2,910 |
| 1 | 16 | 1.49–1.50 ms | 2.21–2.27 ms | 10,430–10,440 |
| 1 | 64 | 1.67–1.72 ms | 4.20–4.51 ms | 35,200–36,200 |
| 8 | 1 | 1.40–1.43 ms | 2.08–2.10 ms | 685–695 |
| 8 | 4 | 1.39–1.40 ms | 1.96–1.98 ms | 2,800–2,810 |
| 8 | 16 | 1.53 ms | 2.14–2.23 ms | 9,980–10,020 |
| 8 | 64 | 1.81–1.88 ms | 3.66–4.03 ms | 31,600–32,600 |

The disk is most of what is left with one client. A durable 4 KiB write to gp3 takes 0.9 ms at the
median and 1.3 ms at p99, because the volume is on the network. Local drives with
power-loss protection take microseconds.

## The state

`colossal-core` and `colossal-store` together, on one thread, with neither a log nor a network: each
record is encoded, read back and applied, and a second thread writes checkpoints. 100,000 agents in
three nested boundaries, messages of 100 bytes, 1 GiB for changes and 1 GiB for redb's cache. The
ranges are three runs of 25 December, before names, walls, tools and people were rules of the core. The
same test is slower since. One run on 27 December, at a load average of 5, did 96,000 messages alone a second, 36,000
with the step that each sets off, and 11,000 steps that take ten messages.

| | Each second | Encode and read back | Read what the step is given | Apply | Checkpoints, on their own thread |
|---|---:|---:|---:|---:|---:|
| Messages alone | 120,000–138,000 | 0.3–0.4 µs | | 6.8–7.8 µs | 5.7–7.5 µs |
| Messages, each with the step it sets off | 52,000–55,000 of both | 0.6–0.7 µs | 3.8–4.1 µs | 13.6–14.4 µs | 1.9–2.5 µs |
| Steps that take ten messages | 31,000–32,000 | 0.5 µs | 7.2–7.6 µs | 23.1–24.3 µs | 14.1–15.0 µs |
| Requests forgotten after an hour | 361,000, in one run | | | 2.3 µs | |

On an AWS `m7i-flex.large` (2 vCPUs, x86-64, Linux 7.0) one run did 45,000 messages alone a second, 22,000 with the
step that each sets off, and 12,000 steps that take ten messages.

- **Applying is mostly looking up rows.** In a profile of messages with their steps, 28% of it read
  rows, half of that from redb. 14% put changed rows into the tree in memory, 12% deleted rows, and
  9% went through ranges of them. Comparing keys, spread over all of these, was 22%.
- **Memory for changes decides what a checkpoint costs.** With 256 MiB for changes and as much for
  the cache, a million messages took 20 checkpoints and 12–18 µs of the second thread each, and the
  first thread waited for it: 53,000–76,000 a second, while the Mac was building other things.

- **Rows in memory are small, and the largest are shared.** Rows are moved and compared all the time, and each takes
  as much room as the largest kind. Since the heads of agents and boundaries and the doors in keys are kept apart, a
  key with its row takes 304 bytes instead of 656. A message with its step reads 60 rows, 43 of them the heads of one
  agent and the three boundaries around it, so a head that is read is shared instead of copied. Reading each head only
  once for a record brought nothing, since the store keeps close at hand what was just read.

  | Making 100,000 agents, and 300,000 messages with a step each | Instructions |
  |---|---:|
  | Heads and doors inside of rows and keys | 288 billion |
  | Kept apart | 247 billion |
  | And shared | 200 billion |

  Instructions hardly depend on how busy the Mac is. The most memory that is taken does, since it goes by when the
  checkpoints come: the same program took 0.8 to 1.6 GB. (The middle of three runs each on 27 December.)

- **Deleting a boundary keeps nobody waiting for long.** With 10,000 sleeping agents in it, all of them on disk, the
  longest of its ticks takes about 1 ms, and about the same with 40,000. Before the store kept where nothing is left,
  the last tick took 2 ms and 8 ms. (Five runs each on 27 December, load average 8 to 10, without those that something
  else interrupted.)

A million agents that sleep after their first step, with their requests forgotten:

| | |
|---|---|
| On disk, in a fresh copy | 285 bytes each, as before: redb rounds its file up |
| On disk, in the file that grew | 2,281 bytes each: redb doubles a file as it grows, and keeps the room of what is gone |
| Sent for a copy | 170 bytes each, and 2.7 s for all of them. It was 224 before limits that are none took a byte each |
| Time to open | 3–6 ms, and 6–13 ms after a crash |
| Memory after opening | 1.1–1.6 MiB |

**What is free in redb's file.** redb 5.0.1 by itself on the Mac, with 240 to 1,040 MB of rows that were put, replaced
and deleted at random, or for a quarter of the agents at once:

- Its pages took 1.67 to 1.80 bytes for each byte of rows of mixed sizes. When all rows were about as long, between 60
  and 5,000 bytes, it was 1.38 to 1.97, but for one case: 2.44 after two of three rows of 1,500 bytes were gone. With 40
  bytes it was up to 2.07. A server takes it to be 2, and so it can think that more is free than there is.
- The file never shrank: 2,282 MB of it were left with 403 MB in use.
- redb can count its free pages, but goes through the whole tree for it. That took 0.2 s for each GB in the system's
  cache. On a disk with 3,000 reads of 4 KB a second it would be over a minute.

To run it:

```sh
cargo test --release -p colossal-store --test cost -- --ignored --nocapture --test-threads 1
```

### What the log takes

The [rig](../engine/README.md) ran a job of 80 tool calls in two turns on each of four unchanged frameworks, against a
made-up provider. The tools answered with pieces of this repository's files. A hook that isn't in the tree wrote the
leader's records down. Without the program's code, as they were before they were packed and as they are now:

| | Requests | Longest | A request to a model | An answer | A round with all its records |
|---|---:|---:|---:|---:|---:|
| Vercel AI SDK | 67 | 49 KB | 22.2 KB → 403 bytes | 1,156 → 567 bytes | 25.9 → 2.4 KB |
| Anthropic SDK | 71 | 40 KB | 9.6 KB → 560 bytes | 1,087 → 539 bytes | 12.8 → 2.3 KB |
| LangGraph.js | 68 | 41 KB | 20.0 KB → 383 bytes | 1,099 → 542 bytes | 23.7 → 2.2 KB |
| OpenAI Agents SDK | 67 | 64 KB | 28.4 KB → 445 bytes | 1,811 → 686 bytes | 33.6 → 2.7 KB |

With five tools called at once in each round, requests take 764, 1,345, 792 and 846 bytes, since five answers are new in
each. With larger answers from the tools the longest requests had 50 to 85 KB and took 420 to 520 bytes.

- **All records of a round together shrink by 11 to 12 times, and by 5.5 with the Anthropic SDK.** With five tools a
  round it is 9 to 10 times, and 2.7. What is left is mostly answers. They are new, and squeezing them alone halves
  them. The Anthropic SDK's requests were short before: it keeps the conversation with the provider and sends all of it
  only when that is gone.
- **Packing a request takes 10–13 µs at the median and unpacking it 4.5–6 µs,** with the reading of the rows, in three
  runs. The slowest took 50 and 19 µs. An answer takes 5–6 and 2.4 µs. The code of a program, 1–2.4 MB, takes 2–5.6 ms
  and 0.5–1.4 ms, and 6 MB take 17–22 and 3–3.6 ms.
- **Small records cost a little more than before.** In turns with the build without packing, on a busy Mac, a message of
  100 bytes took 0.9–1.1 µs more to encode and 0.3 µs more to read back, and a step that takes ten messages 4–7 µs and
  0.5–0.9 µs. Applying them took as long as before, within the noise of that Mac.
- **zstd against the old request beat our own copy ranges.** Ranges with zstd or LZ4 behind them took 13–35% more
  bytes and as long to unpack. zstd's level 3 saved another 5% for twice the time.

### The rules alone

`colossal-core` on rows in memory, as the median of 2,000 to 20,000 times. An agent has 20 values of 1 KB, and a turn
of two steps with a model call between them.

| | |
|---|---:|
| Make an agent with a message | 9–11 µs |
| Read what a step is given | 2.3–2.5 µs |
| Apply its first step, with 20 values and a call | 23–25 µs |
| Apply an answer | 7.2–7.6 µs |
| Apply its last step, which makes the values permanent | 33–35 µs |
| Apply a step that sets one value, 3 deep and 16 deep | 7.9 and 16.2 µs |

In a tree that is 16 deep:

| | |
|---|---:|
| May an agent write to another, at the end of another branch | 6.5 µs |
| May a person at the top do something at the bottom | 1.0 µs |
| Which tool covers an address, if it was handed down from the top | 3.3 µs |

To run it:

```sh
cargo test --release -p colossal-core --test rules cost -- --ignored --nocapture --test-threads 1
```

### Three nodes in one process

`colossal-node` three times on one thread, which does the work of all three, carries their encoded
messages and writes their journals without waiting for the disk. 10,000 agents get messages of 100
bytes, and each message sets off a step that keeps 100 bytes. A message and a step's result are a record
each. The ranges are six runs of `a633f4c` and `7bed09f` on 28 December, on the Mac, with a load average of 2 to 3.

| Messages at once | Records each second | The leader takes in a committed record | It looks up a step's job |
|---:|---:|---:|---:|
| 1 | 13,500–14,400 | 10.6–10.9 µs | 2.7–2.8 µs |
| 10 | 31,000–31,600 | 9.0–9.2 µs | 2.6–2.7 µs |
| 100 | 33,200–33,500 | 9.3–9.4 µs | 2.9–3.0 µs |
| 1,000 | 32,300–32,800 | 9.5–9.6 µs | 3.1–3.3 µs |

- **A record costs a third more than on 26 December.** `6296d06` still does 45,000 records a second on the same day, with
  6.9 µs and 2.1 µs. Doors, names and bounds (`98047f6`) added 3.1 µs to a record and 1.2 µs to a job, and people, keys
  and limits (`9258d64`) another 1.5 µs and 0.4 µs. Others added 1.3 µs until `ec53ea4` won back 3.5 µs, and nothing
  has changed since. Of the work that a profile sees while the nodes take in records, 96% is applying them, and over a quarter of that is comparing keys.
- **Asking at each step how often its program was made anew** (`times_rebuilt`) costs 0.5 µs of a step at most. Without
  it a leader takes 9.2 µs in place of 9.3, and the three do 0.2% more records.
- **From a committed message to its job, a leader takes about 12 µs.** Taking the record in means applying
  it, answering whoever sent it, noting what it sets off and passing on Raft's messages.
- **A boundary that goes on keeps nobody waiting.** The leader then looks for what stood still in it, among all that
  waits in the agents of the same customer. With 100,000 of those, that took 49 to 82 ms in one go, however small the
  boundary. Now it looks at 200 in each round of its loop, which takes 0.11 to 0.17 ms. (Three runs each on 27 December,
  load average 8 to 10.)

- **Turns between customers cost next to nothing.** With 100,000 agents that wait for a job, choosing the next
  one and putting it back in line takes 0.08 µs if they are of one customer, and 0.33–0.37 µs if they are of 10,000. The
  test above takes 0.8% more instructions than with one line for all. (27 December, load average 6 to 13.)
- **This is a ceiling for the kernel's own work, not a rate of a cluster.** Disks, a network and workers
  come on top, and three machines share out what one thread did here.

```sh
cargo test --release -p colossal-node --test cost -- --ignored --nocapture
cargo test --release -p colossal-node --lib cost_of_turns -- --ignored --nocapture
```

## Cost of a worker

A worker (`crates/worker`) runs JavaScript in one engine that all of them share, on
wasmtime 48. "New" is from handing the pool a job to its answer when a process has to start for it, and
"kept" when its worker is there already. Each is the median, of 50 and of 500 runs. The agents are those
in `engine/`, and the step only takes a message in.

The Linux machine is an AWS m7i-flex.large with 2 vCPUs and 8 GB: x86-64, Ubuntu 24.04, kernel 7.0, glibc 2.39.

| | Its start | Made in | Mac, new | Mac, kept | Linux, new | Linux, kept |
|---|---|---|---|---|---|---|
| The engine of the tests | | | 9.2 ms | 0.03 ms | 0.99 ms | 0.05 ms |
| One line | 2.8 MiB | 35 ms | 9.8 ms | 0.14 ms | 1.58 ms | 0.30 ms |
| By hand, with zod | 5.5 MiB | 52 ms | 10.2 ms | 0.33 ms | 2.37 ms | 1.02 ms |
| Vercel AI SDK | 10.9 MiB | 96 ms | 10.0 ms | 0.38 ms | 2.35 ms | 0.98 ms |
| Anthropic SDK | 12.9 MiB | 107 ms | 11.3 ms | 1.3 ms | 5.16 ms | 3.83 ms |
| LangGraph.js | 26.0 MiB | 221 ms | 13.7 ms | 3.1 ms | 10.51 ms | 8.88 ms |
| OpenAI Agents SDK | 29.1 MiB | 288 ms | 10.2 ms | 0.41 ms | 2.31 ms | 0.92 ms |
| Deep research | 133 MiB | 1.0 s | 11.7 ms | 0.93 ms | 3.57 ms | 2.21 ms |

- **Steps share the pages of their start** and copy only those that they write to. This is what that brought in a
  kept worker on the Linux machine:

  | | One line | zod | AI SDK | Anthropic | LangGraph.js | OpenAI | Deep research |
  |---|---|---|---|---|---|---|---|
  | All copied | 1.07 ms | 2.40 ms | 4.08 ms | 7.69 ms | 17.69 ms | 13.01 ms | 65.67 ms |
  | Shared | 0.30 ms | 1.02 ms | 0.98 ms | 3.83 ms | 8.88 ms | 0.92 ms | 2.21 ms |

- **What is left is touching memory for the first time, and JavaScript.** On Linux in a virtual machine on the Mac,
  the first message to the one line took 0.10 ms and 122 page faults, and a second one to the same program 0.01 ms.
  With LangGraph.js it was 3.7 ms and 2.0 ms. To map all pages in advance took as long as it saved.
- **A new worker is slow on the Mac because of macOS:** `sandbox-exec` takes 5.5 ms to start even
  `/usr/bin/true`, and the program starts twice. Linux locks a worker down without either. We stop if a start
  takes over 2 ms there.
- **2,000 idle workers** had 376 KiB each on the Linux machine, where the limit is 1 MiB. On the Mac it was 2.8 MiB,
  counting what they share in each of them. What is a worker's own there was 1.5 MiB, in pages of 16 KiB.
- The program is 1.7 MB on macOS and 1.3 MB on Linux (arm64, static, stripped), without the compiler.

[Linux checks](linux-checks.md#the-worker) has the commands.

### From a job to its record

What the core gives a step becomes texts, a kept worker runs the turn so far again and then the step, and what
the program asked for becomes the core's record (`crates/steps`). A turn with one call after another, on the
same Mac while it was busy with other builds. Each is the median of three runs of 101:

| Answers before in the turn | 0 | 10 | 50 |
|---|---|---|---|
| By hand, with zod | 0.7 ms | 3.5 ms | 28 ms |
| Vercel AI SDK | 2.0 ms | 24 ms | 65 ms |

It grows with the turn because all of that runs again. In the slowest run, one step in ten took longer than 73 ms
by hand and 121 ms with the AI SDK after 50 answers.

```bash
cd engine/rig && cargo run --release cost budget ai-sdk
```

## Cost of a call

A gateway (`crates/gateway`) with 1,000 open calls to a provider on the same machine, over plain
HTTP, in three runs:

| | |
|---|---|
| Until the provider had all requests | 97 to 126 ms |
| Until the node had all answers, once they were sent | 22 to 25 ms |
| Threads | 1,001 |
| Memory for each open call | 89 KiB, on top of 1 MiB |

A call with TLS has another 32 KiB of buffers, which is not measured. macOS counts memory in pages of 16 KiB,
so Linux should need less.

```bash
cargo test --release -p colossal-gateway --test pool -- --ignored --nocapture
```

### While owners wait for a gateway

A machine has at most 500 gateways, and whoever has none waits. The loop of the server hands out calls and places in
each round, and asks the system in each what is new. Here 500 owners have a gateway that is busy, and others with a
call wait. Three runs of `7bed09f` on the Mac on 28 December, with 5,000 rounds each and a load average of 2 to 3.

| | A round, p50 | p99 | Asking the system, p50 |
|---|---:|---:|---:|
| No gateways | 0.1 µs | 0.1–0.2 µs | 12 µs |
| 500 gateways, nobody waits | 0.04 µs | 0.1–1 µs | 63–65 µs |
| 1,000 owners of one customer wait | 3.1 µs | 4–15 µs | 62–64 µs |
| 9,000 more of 100 customers wait | 28 µs | 35–37 µs | 63 µs |

A round looks at 20 owners at most, so it doesn't matter how many more wait. The 500 connections cost more than those
who wait.

```sh
cargo test --release -p colossal --lib rounds_while_owners_wait -- --ignored --nocapture
```

## Cost of the door

A door (`crates/door`) in front of a node that answers at once, over plain HTTP on one machine, with
a load average of 9 to 10. "Nothing" is a program that answers each request with fixed bytes, so it shows what the
system and the client take. Each client sends its next small message once the last one is accepted. The ranges
are three runs of 80,000 messages.

| Clients | Nothing, p50 | A door, p50 | A door, p99 | Messages a second |
|---:|---:|---:|---:|---:|
| 1 | 11–12 µs | 28–29 µs | 73–87 µs | 26,700–33,400 |
| 8 | 32–66 µs | 77–119 µs | 116–387 µs | 61,500–101,400 |
| 64 | 448–501 µs | 592–715 µs | 1.1–1.3 ms | 85,600–102,300 |

- **The door takes about 17 µs of a message** when it has nothing else to do. It would stop us at 300 µs.
- With 64 clients the requests wait for each other, since a door has one thread.

With 10,000 connections, each of which waits for a reply, the door needs for one of them:

| | Memory | All 10,000 are open after |
|---|---:|---:|
| Plain | 39 KB | 0.3–0.5 s |
| TLS 1.3 | 46 KB | 2.2–2.8 s |

The system's own buffers for a connection aren't in it. All of this is from the Mac, and none of it from Linux yet.

```sh
cargo test --release -p colossal-door --test door cost_of_a_small_message -- --ignored --nocapture
cargo test --release -p colossal-door --test door cost_of_waiting_without_tls -- --ignored --nocapture
cargo test --release -p colossal-door --test door cost_of_waiting_over_tls -- --ignored --nocapture
```

### Until a message is accepted

Three servers on one Mac with 1,000 agents, beside three nodes of 0.1.0 with one partition. Each client sends its next
message once the last one is accepted, which is when two machines have it on disk. Each message sets off a step. Two
runs each of `7bed09f` on 28 December, with batches of five seconds and a load average of 2 to 3. "Turns" are messages
a second with all their steps done.

| Clients | 0.1.0, p50 | p99 | Commits a second | Now, p50 | p99 | Accepted a second | Turns |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 7.0 ms | 10–12 ms | 139–149 | 11.2–11.4 ms | 16–17 ms | 90–91 | 82 |
| 4 | 15–19 ms | 27–32 ms | 205–260 | 16–21 ms | 27–33 ms | 190–245 | 171–221 |
| 16 | 14–18 ms | 26 ms | 875–1,060 | 17–18 ms | 31–33 ms | 848–865 | 764–779 |
| 64 | 15–17 ms | 28–32 ms | 3,670–3,980 | 18–20 ms | 31–36 ms | 3,070–3,430 | 2,760–3,080 |
| 256 | | | | 23–24 ms | 132–137 ms | 8,830–9,150 | 7,630–8,170 |

The same with JavaScript:

| Clients | p50 | p99 | Accepted a second | Turns |
|---:|---:|---:|---:|---:|
| 1 | 15–16 ms | 23–26 ms | 64–65 | 58–59 |
| 4 | 20 ms | 33–34 ms | 192–197 | 173–178 |
| 16 | 19–20 ms | 33–35 ms | 767–813 | 692–734 |
| 64 | 23 ms | 36–38 ms | 2,680–2,690 | 2,380–2,420 |
| 256 | 18–21 ms | 175–191 ms | 9,850–9,970 | 2,610–2,740 |

- **A client alone seems to wait for the step of its last message too,** which is saved a moment after the next message
  has come, on the drive that all three machines share. If the client waits 2 ms before it sends, p50 is 6.5 ms. Why
  the same didn't hold up 0.1.0 isn't known.
- With 64 clients it takes 15% fewer messages than 0.1.0 did. Where that goes isn't known either. The tests aren't
  quite the same: here a message goes to any of the machines, and there it went to the leader.
- **JavaScript comes to about 2,700 turns a second,** and the made-up engine to 8,000. More messages than that wait.
  [On AWS](#three-machines-on-aws) it is the processors of the leader that give out.

```sh
cargo test --release --test server how_long_messages_take
cargo test --release --test server how_long_messages_to_javascript_take
```

### Three machines on AWS

`886cc56` on 28 December, with [the procedure](#run-it-on-three-machines), on the same machines as
[0.1.0](#010-on-three-machines): `m7i-flex.large` with 2 vCPUs, gp3 volumes, Ubuntu 24.04, kernel 7.0.0-1021-aws. All goes
through the doors with TLS. The clients send to all three machines, and the agents run JavaScript. This is the second of two
runs. Those numbers of the first that were noted differ by up to 15%, and p99 by up to 40%.

| Clients | Accepted, p50 | p99 | A second | Turns | Reply, p50 | p99 | A second |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 2.4 ms | 3.7 ms | 401 | 397 | 4.0 ms | 5.3 ms | 246 |
| 4 | 4.4 ms | 7.1 ms | 887 | 813 | 5.0 ms | 6.8 ms | 765 |
| 16 | 5.3 ms | 7.9 ms | 2,995 | 822 | 9.8 ms | 18 ms | 1,595 |
| 64 | 8.2 ms | 12 ms | 7,792 | 822 | 38 ms | 159 ms | 1,629 |
| 256 | 19 ms | 41 ms | 12,668 | 802 | 149 ms | 160 ms | 1,707 |

- **This misses the [target](#commit-latency) of 1.5 ms at p50** with any number of clients. 0.1.0 took 1.35 ms with one
  client and 1.7 ms with 64. It had no doors, and its agents were small programs in Rust, so not all of the difference is the
  kernel's. How much is hasn't been measured.
- **Since `d87b507` a message doesn't wait for a round of the majority before its own.** The table is from before, when the
  door had its sender looked up in rows that a majority had just confirmed. How much that saves here hasn't been measured.
  In a model on one Mac, where a write sleeps for 0.9 ms and a message between machines for 0.15 ms, p50 fell from 1.9 to
  1.6 ms with one client, from 2.2 to 1.9 ms with four, and from 8.1–8.6 to 6.4 ms with 64.
- **What is left is one write, the network and two short waits.** With four clients in that model, the leader answers its
  own door after 1.5 ms: 0.9 ms for the write at a follower, 0.2 ms to it and 0.2 ms back, and 0.2 ms until that write may
  begin, since they are spaced by a third of a millisecond. Another machine's door takes 0.5 ms more, for the way to
  the leader and back.
- With four clients it took 1.9 ms longer here than in the model, whose processors were free. The leader's were not: it did
  813 turns a second then, about as many as it can. So messages probably wait for the workers there, but nobody has
  tried it without them.
- **Turns end at about 820 a second, because only the leader runs steps,** and its two processors are busy. Each turn here
  has two steps, with a timer of 5 ms between them. Agents that answer in one step come to 1,700. A follower uses
  a quarter of one processor, and otherwise waits for its drive.
- **Giving a worker fresh memory costs more than the JavaScript.** Of the leader's work while turns are worked off, workers
  take 52%: 28% in Linux, mostly for memory that is mapped, copied at the first write and given back at each step, 19% in
  the engine, and 4% in the worker's own code. The server's loop takes 29% and its writing threads 11%.

### From a message to its reply

Servers as programs of their own, all on one Mac, with doors, workers and disks. Each client talks
over plain HTTP to an agent of its own, which repeats the message, and sends the next one once it has the reply.
The made-up engine shows the kernel alone. Two runs each of `7bed09f` on 28 December, with a load average of 2 to 3.

| Machines | Clients | Made-up engine, p50 | p99 | Replies a second | JavaScript, p50 | p99 | Replies a second |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 1 | 8 ms | 14–19 ms | 114–127 | 8 ms | 14–18 ms | 112–115 |
| 1 | 4 | 28–30 ms | 37 ms | 134–142 | 24–28 ms | 29–39 ms | 138–165 |
| 1 | 16 | 24–35 ms | 30–42 ms | 454–678 | 24–34 ms | 40–42 ms | 466–617 |
| 1 | 64 | 26–38 ms | 33–42 ms | 1,689–2,499 | 24–30 ms | 31–42 ms | 2,086–2,581 |
| 3 | 1 | 14 ms | 20–21 ms | 65–69 | 14–15 ms | 18–19 ms | 68–70 |
| 3 | 4 | 37–40 ms | 61–62 ms | 98–107 | 31–33 ms | 50–54 ms | 119–126 |
| 3 | 16 | 29–37 ms | 52–63 ms | 407–527 | 26–28 ms | 48–49 ms | 543–574 |
| 3 | 64 | 44–49 ms | 72–87 ms | 1,287–1,435 | 33–35 ms | 58–60 ms | 1,723–1,846 |

- **Most of it is the disk.** The message has to be on it before the turn begins, and the turn before the reply goes
  out. One sync took 3 to 4 ms on this Mac, and 9 to 12 ms if four programs asked for one at once. All machines
  share that disk here, so three of them say nothing about three computers.
- With four clients a reply takes longer than with one, since several writes are on their way at once.
- The engine makes no difference that shows beside the disk.

```sh
cargo test --release --test server how_long_replies_over_http
cargo test --release --test server how_long_replies_from_our_engine
```

### What people read

A machine reads for people in the loop that also does everything else, so it reads for at most 2 ms at a time, and
then goes on. These are single reads among 50,000 agents, right after the store was opened and again, with a load
average of 4.

| Read | At first | Again |
|---|---:|---:|
| An agent | 230 µs | 2 µs |
| A page of 100 agents | 471 µs | 151 µs |
| A page of what is stuck, where all agents sleep | 541 µs | 344 µs |
| The same where all ask someone | 462 µs | 339 µs |
| Why an agent waits | 100 µs | 5 µs |
| An agent that asks questions of 7 MB, of which 1 MB is shown | 515 µs | 180 µs |
| 900 items of 1 KB from a list | 2.1 ms | 1.5 ms |

```sh
cargo test --release --lib server::desk::cost -- --ignored --nocapture
```

## An hour of kills

`tests/server` runs three machines on one Mac, and kills or freezes machines, workers, gateways and doors for an hour while
agents work. `c3fd3d7` on 28 December, with both tests at the same time:

| Test | What came of it | Killed or frozen |
|---|---|---|
| Calls of JavaScript agents | 586,564 calls: 583,419 answered, 450 failed, and of 2,695 nobody knows. None went out more often than it may | 1,571 machines, 1,272 workers, 474 gateways and 1,565 doors |
| Messages of people | **Failed after 59 minutes:** one turn ended with "the turn takes too long to run again" | |

macOS doesn't tell us how much processor time a worker used, so there the time that passed counts, also while the test
keeps a worker frozen. We think that ended the turn, but haven't shown it yet. The hour before, with `20c3f4d`, passed: 403,969
messages were each answered once.

## Run it on three machines

The machines need separate drives and [a kernel that we support](linux-checks.md#supported-kernels). They have to
reach each other at port 7300, and a fourth one, from which the load comes, has to reach them at port 7400. It
also builds the programs, so all four need the same system. There, in a checkout with what
[building needs](../CONTRIBUTING.md#workflow):

```sh
cargo build --release --locked --workspace --bins
(cd sdk && npm ci --ignore-scripts)
(cd engine && quickjs/build.sh && npm ci --ignore-scripts && node rig/strangers/fetch.js && node build.js)
mkdir -p target/programs
cp target/release/{colossal,worker,gateway,door} engine/target/{engine.wasm,adapter.js} target/programs
target/programs/colossal init target/load --machines 10.0.0.1:7300,10.0.0.2:7300,10.0.0.3:7300
for machine in 1 2 3; do
  scp -rp target/programs 10.0.0.${machine}:
  scp -rp target/load/$machine 10.0.0.${machine}:load
done
```

On each of the three, with the directory `load` on the drive under test:

```sh
programs/colossal doctor load
programs/colossal serve load
```

Then the load, with the key that `init` printed. First the clients send to all machines, and then only to the one that
leads, as those of 0.1.0 did. `status` says which one that is, here the first:

```sh
key=...
load() {
  COLOSSAL_LOAD_DOORS=$1 COLOSSAL_KEY=$key COLOSSAL_CA=target/load/1/ca.pem \
    cargo test --release --locked --test server how_long_messages_take
}
load https://10.0.0.1:7400,https://10.0.0.2:7400,https://10.0.0.3:7400
target/programs/colossal status
load https://10.0.0.1:7400
```

- Each run makes a boundary of its own with 2,000 agents, and leaves it there. It takes about a minute, and says for
  1, 4, 16, 64 and 256 clients how long a message takes until it is accepted, how many a second are accepted and
  how many have their turns, and then the same until the reply.
- The agents run JavaScript, as a real cluster has no made-up engine. So compare them with the second table of
  [the runs on one Mac](#until-a-message-is-accepted), and remember that these go through the doors, with TLS.
- Each line names the machine that leads. If that changes within a run, or if it isn't the one that the clients
  send to, run it again.
- Record each machine's CPU, memory, system, filesystem, drive and network, the build, and where the clients ran.
  Publish every run, including the ones that failed.

We ran it [on AWS](#three-machines-on-aws), with an engine that had been built on a Mac.
