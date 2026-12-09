# Roadmap

We grow the runtime in small stages. Each stage ends with something that runs, a test that proves
it, and a commit. The target is [the design](design/architecture.md). The order follows the review
in `review/architecture.md`: get the single-agent rules right first, then measure cost, then go
distributed.

## Rules the review asked us to settle early

These shape what an agent sees, so each one lands in the stage that first needs it:

- **Reading state never changes the agent's program.** `kv_get` stays a plain synchronous call.
  If the data isn't in memory, the host waits; the agent never sees the miss. (Review 1.1)
- **Every step is recorded**, including steps that produce no output, together with any randomness
  or time it used. (Review 1.2)
- **One open invocation per agent.** Other requests queue until it finishes. (Review 1.3)
- **One terminal rule.** `Done` commits the invocation's writes. A trap or budget exhaustion fails
  the invocation and discards its staged writes; external calls it already made stay made.
  (Review 1.4)

## Stages

| # | Stage | Done when |
|---|---|---|
| 1 | **Replay after eviction.** One agent reads state, makes a fake external call, is evicted and rebuilt by replay, then finishes. | Done. |
| 2 | **Survive restarts.** The journal is a file and the only source of truth; state is rebuilt from it. A crash at any point resumes correctly, and the pending call can be re-issued. Traps end the invocation cleanly. | Done. |
| 3 | **Many agents.** One runtime hosts many agents, by id, with one open invocation each and a queue for the rest. Waiting agents are evicted. | Done. |
| 4 | **Deterministic limits, time and randomness.** Steps run on a fuel budget; running out fails the invocation. `now` and `random` come from values recorded in the journal. | Done. |
| 5 | **Messages between agents.** An agent can send to another agent; delivery is exactly once through the journal. | Done. |
| 6 | **Real external calls.** A gateway makes HTTP calls on the agent's behalf and holds the credentials. Calls carry stable ids, so a retry after a crash isn't charged twice. | Done. |
| 7 | **Measure the cost** of agents written in Rust and in Go: startup, replay and memory per agent. | Done. The numbers are in [measurements.md](measurements.md). |
| 8 | **Replicate the journal** across three nodes with Raft, and fail over. | Done, with TiKV's raft-rs. Killing the leader mid-invocation loses nothing, and the new leader releases the waiting call again under the same id rather than making a new one. |
| 9 | **Isolation.** Untrusted agents run in separate processes per tenant; the trusted part holds the journal and keys. Agents reach each other only through capabilities, not by id. | Done. Agents run in a worker process per tenant, locked down with Landlock and seccomp on Linux and the system sandbox on macOS. A drill run inside a worker can't open the journal, reach the network or signal the node, and a step that sends through a handle its agent doesn't hold fails. |
| 10 | **Scale-out and operations.** Partitions across nodes, memory tiers, admission limits, replay-based debugging. | A multi-node load test on named hardware. In progress: see the steps below. |

Later review items (channel retirement, attestation base, archive retention, key scoping, signed
results) are picked up when the code they apply to exists. Stage 8 settled the Raft barrier after
election (review 2.2): a new leader serves only once it has committed an entry of its own term.
Channel retirement waits for splits and merges: until then a receiver keeps each sender's place for
good, so a stale copy can never become a second event. Stage 9 kept the gateway and its keys in the
node, and step 3 of stage 10 moved them into a process per tenant; the node still trusts what a
gateway answers, so signed results wait for commit certificates (L5-D1).

Stage 10 comes in steps, each with a test of its own:

1. **Partitions.** Agents are spread over Raft groups by a hash of their id, each group with a
   journal of its own. A message for another partition is journaled where it was sent, leaves once
   that commits, and is acknowledged once it commits where it arrives. Done.
2. **A network.** A node process per machine holds its replicas of every partition and carries
   Raft messages and mail over TCP, sending again what goes unacknowledged. Done.
3. **Steps side by side.** A node runs its partitions on every core, with a worker per core and
   trust domain (L1-D7). Done.
4. **Admission limits.** Per-tenant budgets, and shedding new input first under overload (L6-D5).
   Done for now: what it leaves is under [left for later](#left-for-later).
5. **Memory tiers.** Snapshots, so the log can be trimmed and a restart need not apply all of it,
   and state on disk with memory as its cache (L6-D4). Done.
6. **Replay-based debugging.** Reproducing any committed step offline from a journal (L7-D1).
   Done for now: what it leaves is under [left for later](#left-for-later).
7. **The load test.** Three named machines, with the numbers in [measurements.md](measurements.md).
   In progress: it runs three nodes on one machine until there are three to run them on.

Step 1 fixes the partitions when the nodes start; splits and merges (L3-D8) wait until a partition
needs one. Mail leaves when it commits, again when a new leader serves, and again every second until
it is acknowledged. Partitions don't yet carry the tenant in their key, as L3 asks; that comes with
per-tenant keys.

Step 2 runs a node as `colossal node`, on one thread: it waits on its sockets, hands what arrives to
its partitions, and sends what they produce. Every node holds a replica of every partition. Each
partition's group elects its own leader with raft-rs's pre-vote and check-quorum, set as etcd and
TiKV set them: a tick every 100 ms, a heartbeat every tick, and an election after one to two seconds
without one (L3-D1). A client hears that its input was taken once it has committed. Each input
carries a random 128-bit request id, and each partition remembers the last 100,000 it took, so a
client that hears nothing, or hears that the node lost the lead first, sends the input again under
the same id and it is taken once (L4-D6). SQS's FIFO queues and DynamoDB's client tokens work the
same way.

Gaps remain. Peers and clients aren't authenticated, so a cluster belongs on a private network, and
request ids aren't yet scoped to a principal. The partition remembers a count of inputs rather than
a time, until entries carry the leader's clock (L3-D5). A grant isn't deduplicated, so one sent
again may mint a second handle to the same agent. `colossal node` can't yet be given its tenants'
endpoints. And every replica ticks, even in an idle group; quiescence (L3-D1), as CockroachDB
quiesces ranges and TiKV hibernates regions, waits until a node holds thousands of partitions.

Step 3 starts by taking agents' code out of the partition's path. On the leader, a partition hands
each agent's next step out as a job and journals the worker's answer when it comes back, one step
out per agent, so Raft never waits on an agent (L1-D7). TiKV applies apart from its Raft loop in the
same way, and Restate's partition processor leaves handlers to its invoker. Each job carries a
random seed, and an answer is taken only for the step its agent has out, so one that comes back
after the node lost the lead is dropped and the step runs again.

The node never waits on a worker. Its one thread polls the workers' pipes beside its sockets, as
FoundationDB's and TigerBeetle's event loops wait on all their I/O at once, and the cores' work
happens in the worker processes. Each tenant's steps run in workers of its own, each running one
step at a time. A worker that stops answering fails its step at its deadline and holds up no
other. Starting a worker still waits the 11 ms it takes to lock itself down, and idle workers are
never stopped.

External calls leave the node too, as L5-D8 asks. Each tenant's calls go to a gateway process of
its own, which takes the tenant's endpoints and credentials over its stdin and holds nothing else of
the node's, so the process that holds the journal never parses a response. The node polls gateways
as it polls workers. A gateway makes up to 256 calls at once, each on a thread, since a call mostly
waits on the network and `ureq` blocks, as libuv and Tokio run blocking work on a pool of threads.
It answers each call by id as it returns, so a slow call holds up no other. A gateway that stops
answering is given up on once a call has had its 30 seconds, and its calls fail. A failed call
stays pending until a new leader makes it again. A gateway parses what servers send back, so it
locks itself down as a worker does, but may connect out over IP and read what name resolution
needs: a drill run in its sandbox can't open the journal or reach the host's Unix sockets.

Step 4 starts by sharing the cores between tenants. At most one step per core runs at once,
whoever's it is, and the next comes from the tenant that has used the least core time, counted
from when the node hands a step out to when its answer comes back. A tenant that sends many steps
holds up no other. L6-D5 asks for deficit round-robin, which needs a step's cost before it runs,
and a step's is known only after, so this is start-time fair queuing (Goyal, Vin and Cheng), which
charges afterwards: Linux's CFS orders tasks the same way, and CockroachDB's admission queues order
tenants by what they have used. A tenant that comes back after a quiet spell starts level with the
others, so it takes turns rather than every core until it has caught up. A step that hangs still
holds its core until its deadline.

A tenant that sends more than its share runs sheds new input first, as L6-D5 asks. Each partition
counts the bytes waiting in each tenant's agents' queues, and once a tenant has 16 MiB waiting, the
leader refuses its clients' new input with `Busy` before journaling it, as Temporal refuses signals
to a workflow with too many pending and Orleans refuses requests to a grain whose queue is full.
Call results are never refused, so what is underway finishes and makes room, and other tenants'
input still goes in. A client that hears `Busy` sends again later under the same request id.

Messages between agents count against the same budget, so an agent that holds a capability can't
fill another tenant's queues. A message for an agent whose tenant has 16 MiB waiting goes back to
the agent that sent it as a bounce: an event of its own that names the handle it went through, so
the sender can try again later or give up (L4-D2). In one partition, the leader decides as it
journals the step that sent the message. Across partitions, the receiver's leader decides once and
journals a refusal before it acknowledges, so a copy that comes again once there is room is still
not taken. The bounce goes back on the channel the other way, sent again until acknowledged like
any message, and is never refused itself, as SMTP sends bounces from the null address so that none
is ever bounced (RFC 5321), so bounces can't loop. Each message becomes exactly one event, where
it was sent or as a bounce where it came from.

Mail between partitions waits instead of bouncing where it can, with the credit windows L4-D3
asks for. Each acknowledgement says how much room the agent's tenant has left, and the sender lets
messages for that tenant's agents go only while what it has sent beyond what was acknowledged fits
in that room. It holds the rest, in order. This is TCP's receive window, kept per tenant on a
channel the tenants share, as HTTP/2 keeps one per stream on a shared connection, so that one full
tenant holds up no other's mail. A partition may send another 64 KiB for a tenant before it hears,
as an HTTP/2 stream starts with a 64 KiB window. A held message takes its sequence number only when
it goes, so every replica of the sender releases it alike from the journal. Bounces never wait. A
sender that holds messages asks for the room again every second, as TCP probes a zero window and
QUIC sends `STREAM_DATA_BLOCKED`, so a lost answer can't leave them waiting for good. Held messages
count against their sender's tenant, and a message that would have to wait bounces at once if that
tenant has no room either. To know whose credit a message uses, a grant names the target's tenant,
which the node looks up. The room is not reserved for a sender, as a TCP window's buffer is: several
partitions may each hear of the same room, so a message can still bounce, and the 64 KiB a sender
starts with is spent even when the tenant is full.

Gaps remain. A held message waits for as long as its receiver has no room; timeouts are left to
SDKs (L4). The budget is each partition's own, not a share of one for the whole cluster leased to
each node, as L6-D5 has it. And the rates L6-D5 lists (gas, journal bytes and wake I/O per second,
per tenant) and the share kept for new sessions are still to come. Step 4 stops here for now, since
none of these stands in the way of the load test.

Step 5 starts with snapshots, so a partition's log is trimmed and a restart applies only what came
after (L2-D5). A snapshot holds the partition's state as records that rebuild it from nothing, as
Redis rewrites its append-only file as the commands that make its data: each agent's capabilities
and queue, the steps of its open invocation, the request ids the partition remembers, and its
channels. Agents' state is left to the store, below. An open invocation keeps its steps, so it replays as before, as L2-D5 asks in
never compacting the records of one in flight. The journal file starts with the snapshot.
Compacting writes the snapshot and the entries after it to a new file and renames it over the old
one, so a crash leaves one or the other whole. A partition snapshots once the entries after its
last snapshot outgrow it, and 64 KiB, so compacting at most doubles what is written, as Redis
rewrites its file once it has doubled, and a restart applies at most twice the state. A leader runs
ahead of the log, so it snapshots right after it proposes, when its state is that of the entries
through the last, and saves the snapshot once that entry commits, instead of stopping to let commits
catch up. A follower that needs entries its leader no longer holds is sent the leader's snapshot
instead, as etcd and TiKV do with raft-rs. The leader takes it as delivered: if it was lost, the
follower turns down what follows, and the leader sends it again.

Then agents' state moved to disk, so an idle agent's state costs no memory beyond what the store
caches (L6-D4). Each partition has a store, [redb](https://www.redb.org), which holds what agents'
finished invocations wrote as far as the log has committed, and a step reads its agent's state from
it as the step starts. The leader runs ahead of the log, so it keeps what its steps wrote in memory
until their entries commit, and its next steps read it there. A deposed leader drops it, so the
store never holds what may not commit. The store writes without syncing, and a crash loses what it
wrote since it last synced. Every write sets keys to what the log says, so applying the log again
from before then ends in the same state. The store is synced before the journal is trimmed behind a
snapshot, as etcd commits its backend before it compacts its log, so the entries a crash needs are
always there. Snapshots leave agents' state out, except that one sent to a follower carries the
leader's store, read as it goes out. It may hold what later entries wrote too, and the follower
writes those again on its way. The design picks an LSM tree that keeps values apart from keys
(L2-D4); redb is a B-tree, as etcd's bbolt is, chosen for having no dependencies and no threads of
its own. It writes each value once per put too, but rewrites a page for a small one, and gate G2.4
will tell whether that costs too much.

Step 6 keeps the log's whole history and runs it again. An agent's state at the start of an
invocation is a function of the log, which is why reads aren't journaled (L1-D3), so a step needs
only its agent's code and the log before it to run again. Compacting now first appends the entries
it trims to an archive beside the journal, and syncs it, as Postgres archives its WAL before
recycling it, so a node keeps its partition's history from the first entry (L2-D5). The archive is
cut into segments of 64 MiB, as etcd cuts its log, and each opening of the journal starts a new
one, so a crash can only leave a segment's tail unfinished, while the log still holds what it
lacks. `colossal replay` reads a stopped node's journal and archive, applies the history from the
start as a follower would, and runs each step of the agents it is given again in a worker: from
the same state, event, earlier steps, time and seed, on the same fuel. It reports each step whose
outcome, held to the same rules, differs from the journal's, as Temporal's replayer checks a
workflow's code against its history. Divergence is reported, not fatal (L7-D1). At the end of
every simulated run, the tests replay each node's journals.

Gaps remain. A node that took a leader's snapshot in place of entries it lacked has a gap in its
history, and replay stops there, since the snapshot carries the leader's store as it was when
sent, not as of the snapshot's last entry; another node's journal replays what follows. The
archive keeps every entry, with no retention class yet, and its sync costs about 8 µs an
invocation in the cost measurement ([finding 8](measurements.md#what-this-tells-us)).

Step 7 puts the cluster under load. Three `colossal node` processes on one machine hold 1,000
agents, and clients each send one event at a time and time its commit, as YCSB's clients do, then
check that every event's step ran. It runs with one partition and with eight. The client now keeps
a connection to each node, as HTTP keeps connections alive; one for each request would use up the
machine's ports in about ten seconds at these rates. And `colossal node` gives agents that run the same
file one template, so a worker compiles it once. What the test found is in
[measurements](measurements.md#three-nodes-under-load): a commit waits on the drive, and a node
syncs each partition's journal on its own, so eight partitions commit a fifth as much as one. One
write-ahead log for all of a node's partitions, as TiKV's raft-engine keeps, is the change that
follows from it.

A node does no I/O itself, so tests can also run three of them on a simulated network, as
FoundationDB and TigerBeetle test theirs: a seed picks how often messages are lost, repeated and
delayed, how often nodes crash or are cut off and how often clients give up waiting, and then every
choice along the way. The test checks after every tick that no two nodes lead a partition in the
same term. Election timeouts come from a generator seeded with the node's id, not raft-rs's unseeded
one, so a seed replays exactly. Clients send each event again under its request id until a leader
acknowledges it, sometimes while an earlier copy is still on its way. Once the faults stop, every
client must hear that all its events committed, every node must agree on every agent, and every
event must be counted exactly once.

Stage 8 runs the nodes in one process. Raft is [raft-rs](https://github.com/tikv/raft-rs), the
library TiKV runs on; it does no I/O, so our journal stores its log and the caller carries its
messages. The caller also ticks the clocks, and can make a node campaign at once, as the design's
controller would by leader transfer; a network between machines came with stage 10. Stage 8 left two
simplifications. The whole log stayed in memory and was applied again after a restart, until step 5
of stage 10 added snapshots. And the sender of an event wasn't told when it committed, so an
event sent to a leader that died first could be lost; step 2 of stage 10 added receipts, which tell
the caller once its input has committed.

Stage 9 sends a worker one step at a time, with the agent's state and the invocation's steps so far,
and takes the answer only as the reply to that step. Everything in it is checked as untrusted input,
and a worker that dies or answers nonsense fails the step, as a trap would. A worker can't act on
other processes either: seccomp denies it signals, and changes to their limits and scheduling, and
Landlock denies tracing them. A worker that stops reading or answering fails its step once it has
had ten seconds for each step it runs or replays, far longer than fuel lasts, so budgets stay gas.
Workers also ask the kernel for L1-D7's flushes between trust domains: a branch predictor barrier on
each switch and no speculative store bypass, where the CPU needs them, and an L1D flush where the
host enables one (`l1d_flush=on`, which needs SMT off, or the kernel kills the worker). A stalling
worker held up the node that long, and each tenant had one worker, until step 3 of stage 10 ran
steps beside the node's loop, one per core. Two gaps remain. Keeping a
domain's SMT siblings to itself is left to the host. And macOS's sandbox comes from `sandbox-exec`,
which Apple deprecates with no replacement for programs outside its App Sandbox, so macOS is for
development and production targets Linux.

The journal file stays our own: one Raft group needs little from it. When stage 10 puts many
groups on one machine, they should share one write-ahead log, and TiKV's raft-engine, which is
built for that, is the first candidate.

Python agents come later, together with snapshots. Stage 7 showed that a language runtime's
start-up, not its steps, is what costs: Go's is about 85 µs and 1.4 MiB per fresh instance, and
CPython's is expected to be larger. Starting instances from a snapshot taken after start-up is the
design's answer, and a Python agent on snapshots is where its biggest open question, G1.4, gets
settled.

## Left for later

What the steps so far left undone, gathered in one place. Each waits until a real need shows.

- **Admission.** Per-tenant rates for gas, journal bytes and wake I/O per second (L6-D5). A share
  of capacity kept for new sessions, so work in progress can't crowd them out [R3-B5]. Budgets
  leased to each node from one for the whole cluster, rather than each partition's own (L6-D5).
- **Workers.** Idle workers are never stopped. A step that hangs holds its core until its
  deadline. Keeping a trust domain's SMT siblings to itself is left to the host.
- **Operations.** `colossal node` can't be given its tenants' endpoints. Idle groups still tick,
  until quiescence (L3-D1). Many groups on one machine should share one write-ahead log, as
  TiKV's raft-engine does: the load test measured what syncing each on its own costs. A read waits
  behind whatever the node's loop is syncing.
- **Security.** Peers and clients aren't authenticated, so a cluster belongs on a private network.
  Request ids aren't scoped to a principal, and partitions don't carry the tenant in their key
  (L3).
- **Snapshots.** A snapshot for a follower is read from the store in one go on the node's thread,
  which stalls the node's other partitions meanwhile, and goes as one message, so a partition's
  state must fit in a 64 MiB frame; TiKV streams its snapshots in chunks.
- **Replay.** The archive keeps every entry, until retention classes (L2-D5) drop the segments
  behind a base: a snapshot of the whole state, agents' included. A node that took a leader's
  snapshot can replay past it only once the snapshot carries the state as of its last entry, which
  needs the store to keep the index it has applied, as etcd keeps its consistent index in its
  backend. Compaction copies what it trims into the archive; a journal cut into segments, as
  etcd's is, would move them there whole instead. Replay has no debug hooks yet, runs on the
  current engine only, where L7-D1 runs old profiles in microVMs, and asks for no authorization
  beyond the files (L7-D5). The auditor that samples invocations and replays them (L7-D3) is still
  to come.
- **State.** A step reads its agent's whole state, not only the pages it touches (L2-D4). An idle
  agent's queue and capabilities still stay in memory, which L6-D3 would empty. Each partition has
  a store of its own, where TiKV shares one per node. Nothing deletes a key yet; a delete would have
  a follower clear its store before taking a leader's.
- **Messaging.** A grant isn't deduplicated, so one sent again may mint a second handle. A
  partition remembers a count of inputs rather than a time, until entries carry the leader's clock
  (L3-D5). Channels are never retired, until splits and merges need it.
