# How a cluster behaves

What an operator or a client's author can rely on: when a send is durable, what a retry does, what
an external call promises, and how a node recovers. The [limits](limits.md) give
the budgets, and the [design](design/kernel.md) says what the next release changes.

## Partitions and delivery

A fixed hash of the agent ID selects the partition. Every node holds every partition. Each
partition elects its own leader. More partitions allow independent leaders and do not add
storage capacity. Placement and membership are fixed.

A fault moves leaders to other nodes. So that they spread out again, each partition prefers one
node: partition `n` prefers the one at position `n` modulo the number of nodes, in order of node ID.
Every 30 seconds a node that leads a partition hands it to the node that the partition prefers. It
does so only if that node answers and, within a second, has every entry logged until then.
While the lead moves, the old leader takes input but proposes none of it. If the lead has not moved
after a second, the old leader proposes it. If it has, senders hear that the outcome is unknown and
send the input again under the same request ID, as `Client` does. As after any change of leader,
steps that were running start over, and calls without a recorded result go out again with the same
idempotency key. A program that drives a `Runtime` itself chooses its leaders.

The sender journals each message with the step that produced it. New delivery, periodic resend
and acknowledgement all stop at the committed sequence. A leader that loses its quorum cannot
send a speculative payload under a sequence its successor will reuse. The receiver journals
either admission or refusal before acknowledging. A refusal returns one bounce to the sender.
A new leader reconstructs the committed outbox and resends pending mail.

## Network and retries

A leader serves after committing and locally applying an entry in its term. The server ticks
every 100 ms and requests retransmission every ten ticks. It batches partition writes into one
versioned write-ahead log. Partitions share a disk sync. Raft responses that depend on durability,
client receipts and external effects wait for the required persistence and application.
[Writer threads](storage.md#journal-writer) sync up to three batches at once. The TCP loop
can still handle heartbeats, workers and receipts for already durable entries during a sync.
A partition goes on while its checkpoint syncs, and pauses only to install a leader's snapshot.
Flushes on one socket share a 256 KiB application write budget per poll turn.

- A successful send acknowledges the input. The agent can still be waiting to execute it.
- `Client::state` waits for a fresh Raft quorum and local application through the read index.
  Reads in a batch share that round. A partition queues at most 1,024 reads. Local
  `Node::state` and `Runtime::state` expose committed state that can be stale.
- Persist your request ID before calling `Client::send_once` or `Client::grant_once`. Each
  partition remembers the latest 100,000 distinct keyed requests across both methods, including
  the original grant handle. A different request under the same ID is refused. After eviction
  the same ID can execute again. A different partition has a separate window.
- A node that owes a client an answer, or is still reading its request, says so every half second.
  `Client` waits for as long as it hears that, however slow the node's disk is. After two seconds of
  silence it takes the node for gone and tries the next one, with the same request ID if it was a
  send or a grant. It makes up to 200 tries.
- External listeners and clients require [mutual TLS](transport.md). A client can read,
  watch, send and grant within its tenant. Retry IDs are scoped by tenant and principal. Only a
  pinned peer can send Raft traffic or mail. Plaintext loopback trusts every local process.
- Pending receipts are limited to 4,096 per node. A batch of state replies has a 64 MiB
  allowance across partitions. Excess reads get `Busy` before loading another large state.

## Workers and calls

A fixed execution profile and the module bytes determine a SHA-256 revision. The first
journaled work for a registered agent binds its ID to that revision and tenant. Reopening
with a different binding fails. There is no in-place migration. A replacement worker retries
an interrupted job once with the same inputs and a fresh attempt ID. Repeated failure or
divergence stops execution and preserves the accepted event for recovery. A guest trap or
fuel exhaustion ends that invocation.

An invocation that ends without finishing leaves its time and how it ended in the agent's state,
under `rt.failed`: `1798029584717033000 failed` after a trap or a broken rule, in nanoseconds since
1970, and `refused` where its partition had no room for what a step did. A later failure replaces
it, and later successes leave it. The agent can read it to start over or tell its user, and
overwrite it. A client sees it in `Client::state`.

The server runs one step per core at once, on at most 16 cores. A tenant can have two per core
running and queued. The server holds 64 in all, and past that takes one from each tenant that has
none. It rotates through partitions, tenants and ready agents. The queue runs the tenant that has
used the least time first. So a tenant that is always busy delays another's step by the rest of a
step, not by its own backlog. Steps are not preempted.
Before proposing, the server can reuse idle workers with the tenant's module already loaded.
It stops after eight passes, a pass with no answers, or a 500 µs scheduling window. If the
writer is free, one new input and its only warm step can share a sync via an extra pipe poll
of up to 50 µs. The OS can wake the node later. The time check cannot interrupt an individual
pass. Cold starts and retries can overlap a pending sync. Workers retire after 30 seconds idle.
The node goes on while a worker starts. Each run or replay step has a ten-second host deadline in
addition to guest fuel, and a new worker starts and compiles the module within it.
Limits include 16 MiB per module, 64 MiB of guest linear memory, 4,096 outputs per step and
an 8 MiB encoded answer. Execution profile 3 limits final state and open history to 16 MiB
each and requires an invocation to finish by step 64. A budget rejection terminates that
invocation and preserves the evidence for replay. See [execution limits](limits.md).

`kv_get` sees the invocation's own writes, including across waits. `Done` commits them. A
later trap discards them. Calls and messages released by an earlier committed step can already
have happened. An invocation blocks later events until it finishes. Applications must account
for both rules.

### HTTP contract

Pass `--idempotent-endpoints FILE` before agent specifications on every node. Each line contains
four tab-separated fields in this order, with no header. A fifth field, `stream`, lets clients
[watch its replies arrive](#watching-a-reply).

```text
1	amount	https://provider.example/amount	BEARER_TOKEN
1	model	https://provider.example/model	BEARER_TOKEN	stream
```

Keep this file private and outside version control. Every node must agree on tenant, endpoint
name and provider. The guest sends a name followed by an optional newline and POST body.
The gateway uses HTTPS, allows plain HTTP on loopback for testing and refuses redirects.
Register only providers that deduplicate `Idempotency-Key` atomically and return the original
result for the entire recovery window. A crash after remote acceptance and before local
commit can cause another HTTP attempt. A stable key alone cannot prevent duplicate charges.
Give the others a [file of their own](#providers-that-would-act-twice).

The gateway tracks queued, active and undrained calls by ID. Per node it admits 1,024 calls and
64 MiB of requests, and a tenant has at most 256 calls on the way. Each request or
result is limited to 8 MiB. Large replies wait for room in their gateway and in the node, which
have [budgets](limits.md#node-and-transfer-budgets) for them. Of the calls that wait, the tenant with
the fewest on the way goes next, and its oldest invocation before its others. An invocation's history
takes memory until it ends, so a partition with little room left for histories has few calls out.
A dropped connection, a 408, a 409, a 429 or a 5xx may pass, so the gateway tries the call again with
the same key. Providers answer 409 while an earlier attempt with that key still runs, as one from
before a change of leader may. The gateway waits up to 100 ms the first time and twice as long each
time after, up to 20 seconds. Each wait is cut by up to half, by the call's ID, so that calls that
failed together spread out.
Resolving the host's name and connecting to it may take 10 seconds each before that counts as a
failure too. The gateway gives up ten minutes after the call began. Then, or at once after a
redirect, any other 4xx or a result over 8 MiB, the call has failed. If the gateway process itself
stops, the node makes its calls once more in a new one, with the same keys and ten more minutes.

A failed call resumes its agent with an input of its own, tag 3 and the reason as text, where a
result has tag 1. The agent decides what to do: call again, answer without it, or finish. It is
journaled like a result, so the agent hears the same after a failover and in a replay. The reason
`refused with status 404` means that the provider answered so for this key, and `provider outcome
unknown` that time ran out, so the provider may or may not have acted. Nothing else that the provider
said is passed on. Calling again makes a new call with a new key. An agent that doesn't know the tag
traps, which ends that invocation and lets the agent take its next event.

### Providers that would act twice

A provider that ignores `Idempotency-Key` pays or books again when a call is repeated. Put its line
in the file that `--once-endpoints FILE` names, after any `--idempotent-endpoints`. The lines have
the same fields, and a name of a tenant's can be in only one of the two files.

The leader commits a claim on such a call before it sends it, which costs each call one more commit.
No node sends a claimed call that another may have sent. The gateway tries again only if it couldn't
connect or the provider answered 429, for up to ten minutes. A failure that the agent hears of means
that the provider did not act: any other 4xx except 408, or `provider could not be reached`.

After anything else the provider may have acted: a lost connection, a 408, a 5xx, a redirect, a reply
over 8 MiB, ten minutes without an answer or a crash. The call is then held, and its agent waits
through restarts and failovers until an operator has looked it up at the provider and settled it.

```sh
colossal calls DEPTH NODES --tls DIR list
colossal calls DEPTH NODES --tls DIR show AGENT
colossal calls DEPTH NODES --tls DIR settle AGENT CALL --happened REPLY_FILE
colossal calls DEPTH NODES --tls DIR settle AGENT CALL --did-not-happen "no such payment"
```

`DEPTH` and `NODES` are as for `colossal node`, and `DIR` holds the certificate of an
[operator](transport.md#authority-and-retries). `list` prints each call without an answer, and `show`
adds its request. `settle` takes the call's ID, which the provider got as `Idempotency-Key`. With
`--happened` the agent gets the file as the provider's reply. With `--did-not-happen` it gets a
failure with that reason, of at most 1 KiB, and may call again. The journal keeps the operator's ID,
the time and the outcome, and [`colossal replay`](#offline-replay) prints them. If `settle` says that the
request may or may not have taken effect, look at `list` again: a settled call is gone from it.

Only a call that `list` shows as `held` can be settled. One that shows as `sending` may still be on
its way. A new leader can't tell what became of the calls that an earlier one claimed, so it shows
them as `sending` for its first ten minutes and five seconds. If the earlier one gets an answer by then,
it passes it on and the call needs no operator. A machine that freezes just before it sends a call
can still send it when it wakes, however late. Before you settle a call after a failover, make sure
that the old leader answers again or is switched off.

A trusted embedder that makes its own calls can use `Runtime::claim_call` for such a provider.
Use a fresh token, propose the claim and wait for `Receipt::Committed(token)` before making
one submission. Never send on an unknown receipt. A crash after commitment can leave zero
or one physical submissions. The new leader keeps the call paused, through restarts and
compaction, until it receives evidence: inspect `uncertain_call`, check the provider's receipt,
and supply the result via `resume`, or what went wrong via `fail`, and `propose`.
This cannot revoke an earlier host's authority to send. Fence that host before authorizing
a replacement outside the runtime.

### Watching a reply

`Client::preview` shows what has come so far of the reply that an agent waits for, such as a model's
answer that streams in over a minute. It is off for an endpoint until its line ends in `stream`,
since clients then see the provider's bytes as they are, before the agent does.

Only the committed result counts. The agent gets it whole, in one input, and nothing of a preview is
journaled, replicated or replayed. The leader answers from memory without asking a quorum. It keeps
the latest 64 KiB, and drops them once the reply is whole, so the end may never show. When the reply
starts over, after a lost connection or on a new leader, it has another stream number, and what
came before is void. Take the answer from `Client::state`.

A client asks again for more, from where it got to. The gateway passes on each piece as it comes, up
to 50 a second for each call.

## Admission

The leader charges the full message and a fixed 32-byte envelope before admitting input. Each
tenant has a 16 MiB admission threshold per partition for queued events and held mail.
A full tenant receives `Busy`. Results bypass the input allowance. Unregistered client
targets are refused. The lower-level runtime can still park records for agents registered
later. Assigning parked records to a tenant and returning bounced mail can take it over
the threshold. See [kernel limits](limits.md) for the partition and node budgets.

Inter-partition credit starts at 64 KiB per receiving tenant and updates on acknowledgement.
A sender probes for new credit every second. A held message that cannot fit at its sender
bounces. A bounce cannot bounce again. Each partition reserves space for incoming traffic
and applies a separate 32 MiB limit to results awaiting continuation. The server retries
retained results while keeping other partitions eligible for gateway work. The
[resource budgets](limits.md) cover logical work and buffers. They do not cap process RSS.

## Storage and recovery

Use `colossal backup DIR COPY` on a stopped node and `colossal restore COPY NEW_DIR` to
restore into a new directory. Keep identity, membership and depth fixed. Preserve the original
binary and data for rollback. Older journal
formats and execution profiles need the binary that wrote them. The [storage guide](storage.md)
lists what this build can open. Never delete a store to force an upgrade.

The journal batches small appends across partitions, and checks frame lengths and contents.
Opening drops a last batch that a power cut left unfinished. Any other damage requires repair
from a known-good copy. A store records the journal identity,
group and applied index in the same redb transaction as the writes. The store must cover the
last local compaction and cannot lead the log. A missing required store fails startup. A shared
write failure stops the node.

Compaction syncs the store, with the snapshot in it, and archives trimmed entries before the
journal records where the log now starts. A store without that snapshot fails startup. A leader
keeps what its last compaction trimmed in memory until the next one starts. A follower that is
behind by less catches up from those entries, and one further behind gets a copy of the store. The
leader then keeps [what it trims meanwhile](limits.md#deployment-boundary) until the follower has it.
A whole-file rewrite reclaims space once the journal is at least 64 MiB and at least twice
its live size. A server can move to a [prepared file](storage.md#journal-writer) sooner.
Node groups start compaction at 1 MiB of entries and standalone runtimes at 64 KiB. TCP streams stored values from a pinned read view into a replacement store.
The [installation protocol](storage.md#peer-snapshot-recovery) keeps those values out of
the Raft snapshot and journal. The [256 MiB limit](limits.md) still applies to metadata
and to self-contained snapshots used by embedded callers.

## Offline replay

Run `colossal replay DIR/journal DEPTH ID:TENANT:WASM ...` on a stopped copy. Supply the
original tenant and module. Replay runs the selected agents from recorded input and compares
the outcomes without invoking providers. It also prints the calls that operators settled.
Mismatched revisions are reported without executing the replacement. A missing history, gap,
divergence, unproven tail or zero executed steps gives a nonzero exit. A persisted commit index can
lag a live quorum. An unverified tail needs independent evidence. A follower that installed a peer
snapshot can lack earlier history.

Replay builds each agent's state from entry 1. On a node that has deleted its oldest history under
[`--keep-history`](storage.md#history-on-disk) it runs nothing, reports that entry 1 is missing and
exits nonzero. Every node archives the same log, so leave the option off on one node and replay a
copy of that one.

Replay and backup both check interrupted archive appends against later segments and
the live journal. A conflicting overlap fails verification.
