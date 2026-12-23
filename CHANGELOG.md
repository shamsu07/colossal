# Changelog

Colossal has no releases yet. This file starts with what the first one will contain, and each
release will list what changed for operators and for agent authors.

## Compatibility before 1.0.0

- All nodes of a cluster run the same build. Rolling upgrades aren't supported.
- Nodes need [Linux 6.8 or later](docs/linux-checks.md#supported-kernels) on x86-64. macOS is for
  development.
- The journal format is `COLWAL` version 3. A change to it, or to how records are encoded, will be
  listed here with the way to move old data. Tests pin both.
- The protocol between nodes and clients, the Rust API and the command line can change in any
  release.
- An agent's history replays only under the execution profile and module that made it. See the
  [storage guide](docs/storage.md) for what each build can open.

## Unreleased

- Agents that send their model the whole conversation at every step cost far less. The log holds
  each result once, where it held it twice, and only what a request adds to an earlier one. A
  waiting agent keeps the requests that were answered as digests. This changes what a history
  counts, so the execution profile is now 3, and agents bound to profile 2 need the build that
  bound them.
- A follower that is briefly behind catches up from the leader's log. It used to need a copy of the
  whole store after any compaction.
- A node that comes back after a power cut can vote again within seconds. Its peers used to wait for
  TCP to notice that their old connections were dead, which could take a minute.
- A node that was frozen for seconds no longer makes a leader's memory jump when it goes on. It
  answered every heartbeat that had come meanwhile, and the leader sent it the same entries again for
  each answer. In one run that took 1 GiB for half a minute.
- Leaders spread out again after a fault. Each partition prefers one node, and whichever node leads
  it instead hands it back within about 30 seconds of that node catching up. One node could end up
  leading most partitions until the next fault.
- A client leaves a node that freezes or is cut off after 2 seconds, where it used to wait 10. A node
  that is only slow says every half second that the answer is to come, and the client waits for it
  without sending its request again.
- A gateway tries a call again, with the same key, when its provider drops the connection or answers
  408, 409, 429 or 5xx.
- A call may take ten minutes, up from 30 seconds, with all its attempts. An agent can wait for a long
  model answer, and for a provider that is gone for some minutes.
- The reason that a call failed gives the status code when the provider refused it, such as
  `refused with status 404`. `provider outcome unknown` now only means that time ran out.
- When a gateway process stops, the node makes its calls once more in a new one, with the same keys.
  All of them used to fail.
- A gateway process stops as soon as its node does. It used to go on until its calls were done.
- A node goes on while a worker or gateway process starts. On a busy machine the wait could stall it
  long enough to lose its partitions, and then stall the node that took them over.
- A tenant can have 256 calls on the way at once on each node, up from 16, and a node 1,024, up from
  64. A gateway keeps as many connections open for the next calls. Nodes and gateways raise their own
  soft limit on open files to 4,096, so give them a hard limit of at least that.
- When calls wait, those of the invocations that began first go first, and a tenant with many of them
  no longer holds up another. A partition that runs short of room for the histories of open
  invocations makes fewer calls at once, so that it can finish what it has started.
- Replies to calls count toward a node's memory by their real size, where each call used to reserve
  8 MiB. A gateway process takes in at most 64 MiB of large replies at once.
- Clients can watch a model's answer arrive with `Client::preview`, before the agent has it whole. An
  endpoint opts in with a fifth field, `stream`. See [watching a reply](docs/semantics.md#watching-a-reply).
- An agent is told when a call fails, and why, as an input with tag 3. It used to pause until an
  operator stepped in. Embedders tell it with `Runtime::fail` or `Node::fail`.
- A step can compute for about 150 ms, ten times as long as before. All the steps of an invocation
  share eight times that.
- An agent's state says when an invocation last ended without finishing, under `rt.failed`. Nothing
  used to say so.
- `colossal node ... --keep-history GIB` bounds the history that a node keeps on disk for replay.
  Without it nothing deletes any, as before. A node that has deleted some can still be backed up and
  restored, and `colossal backup` prints the entry each such partition's history starts from. Leave
  the option off on [one node](docs/storage.md#history-on-disk), since replay needs all of it.
- Tenants take turns on the cores, however many busy agents each has. A tenant with nothing running
  goes next, however much another has waiting in however many partitions.
- Up to 64 worker processes stay ready between steps. A node with more tenants than twice its cores
  used to spend its time starting workers.
- The journal ends in zeros, and each batch starts with a mark, on a page of its own. This build
  opens the version 2 journals that earlier builds wrote and rewrites them as version 3, which
  those builds refuse. Take a backup first if you may need to go back.
- Commits are faster: up to three journal syncs at once, entries that go to followers while the
  leader's disk is busy, ready sockets only, buffered store writes, and compaction beside commits.
  The [measurements](docs/measurements.md) have the numbers. On Linux, mount the data volume with
  [`lazytime`](docs/storage.md#journal-writer).
- Large events no longer stall a partition. A follower takes 32 MiB of a group's entries while its
  disk is busy, where it used to drop what came after 256 KiB, and a leader sends at most 16 appends
  ahead of the answers.
- A slow disk costs a leader its lead less often. A follower answers heartbeats at once, where it
  used to wait until its earlier writes were on disk, and also once it takes no more entries. A
  node's main thread no longer writes to the stores.
- A follower catches up on a large partition while writes go on. The leader keeps the entries that
  come after the snapshot it sends, up to 256 MiB, where it used to trim them and start over.
- Steps start faster. A worker keeps their memory mapped and clears it between steps.
- `colossal` with no arguments prints its usage. The demo is `colossal demo`, and it runs in a
  directory of its own.
