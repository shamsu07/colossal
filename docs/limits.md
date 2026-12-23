# Kernel admission and execution limits

Each partition keeps its own counters. A busy partition cannot borrow another partition's
allowance. Multiply each partition limit by the number of partitions on a node. For example,
eight partitions can hold 512 MiB of charged events and mail across all tenants.

| Scope | Allowance | At capacity |
| --- | ---: | --- |
| One tenant in one partition | 16 MiB admission threshold for inboxes and held mail, including 32 bytes per message | Client input gets `Busy`. An agent message can bounce. Bounces and parked records assigned on registration can take a tenant over this threshold. |
| All inboxes, parked records and outbound mail in a partition | 64 MiB, including 128 bytes per message | New client input stops at 48 MiB. Incoming mail that cannot fit gets no acknowledgement and retries. |
| Outstanding invocation histories in a partition | 64 MiB | A partition has at most one call out for each 256 KiB left, and may always have one. A step asking to wait beyond this budget fails before its call is released. |
| Results accepted by a partition and awaiting continuation | 32 MiB | The server keeps excess replies and pauses new gateway admissions for that partition until it can retry them. Calls on the way go on. |
| Jobs handed out by a partition | 16 jobs and 128 MiB of charged inputs | Further jobs stay ready. A new job needs 64 MiB of headroom before loading state. |
| Uncommitted records in a partition | 64 MiB admission threshold | New input and job starts pause. Already running steps, responses and reconciliation markers can add bytes beyond this threshold. |
| A partition's log while a checkpoint syncs | 64 MiB admission threshold | New input and job starts pause, as above. A follower drops appends until the checkpoint is done, and the leader sends them again. |
| Capability grants in a partition | 100,000 | A fresh grant gets `Busy`. Existing keyed retries keep their handles while in the retry window. There is no revocation yet. |
| Worker processes per pool | One running per core, up to 16. Up to 64 including idle processes | At most one additional wave waits. A tenant without a process takes the place of the one idle longest. |

A proposal splits into entries between operations after 32 MiB. An invocation step and
all messages it sends stay in one entry. Each entry releases its own effects and receipts
only after commitment. A deposed leader drops its speculation, rebuilding counters from
the committed log and snapshot.

## One invocation

An invocation may retain at most 63 waits and 16 MiB of history. A wait costs 128 bytes
plus its input result and each output's payload plus 64 bytes. Once a call is answered its
request costs 32 bytes, for a digest, unless it is the invocation's longest so far. An agent that
sends its model the whole conversation again each time therefore holds about two copies of it: the
results, and the longest request. Step 64 must finish.

A step gets one billion units of fuel, about one per Wasm instruction, or some 150 ms on a cloud
core. All the steps of an invocation share eight billion. Every step first runs the earlier ones
again, so that bounds how long one holds a core. A step that runs out fails its invocation.

The final state can occupy 16 MiB, counting each distinct key and value plus 64 bytes. The last
128 bytes are kept free for `rt.failed`, which says when an invocation last
[ended without finishing](semantics.md#workers-and-calls).
Repeated writes to one key count once in final state. These limits leave room in a 64 MiB
worker request for the event, all earlier waits and an 8 MiB call result.

If a step would exhaust history or emit more mail than the partition can retain, the
leader records the rejected answer as record kind 20. Replay verifies the answer even
when replaying a single agent. Every replica discards the invocation's staged writes,
consumes its event and skips that step's effects. State overflow fails the invocation
before accepting the final step. Calls or messages released by previous committed steps
remain effective. A committed input receipt alone cannot establish that an invocation
succeeded. One that didn't is in the agent's state, under `rt.failed`.

## Node and transfer budgets

A node accepts depth 0 through 4, or 1 through 16 partitions. The 16 MiB redb cache
per partition therefore has a 256 MiB combined allowance at maximum depth. Nodes
previously created with greater depth need their original build and layout.

| Scope | Limit | Pressure response |
|---|---|---|
| Pending write receipts | 4,096 per node, including duplicate retries | New sends and grants return `Busy`. |
| Gateway calls | 1,024 slots and 64 MiB of requests per node, including calls with retained replies. 256 calls on the way per tenant. | Additional calls wait. The tenant with the fewest on the way goes next, with the call whose invocation began first. Shared capacity can fill across partitions. |
| Gateway processes | One per tenant with calls on the way, and up to 64 including idle ones | Starting one more stops the idle ones. |
| Open files | A node and each gateway raise their soft limit to 4,096, or to the hard limit if that is lower | A node that cannot open a worker's or gateway's pipes stops. It leaves new connections waiting. |
| Gateway replies in the node | 512 MiB per node, counting the replies that wait for a busy partition, plus the one being read from each gateway | Stop reading from gateways until partitions take some. |
| Previews of replies in the node | The latest 64 KiB of each, so 64 MiB for 1,024 calls. Answers to clients share the 64 MiB of state replies. | A client that falls behind sees a gap. Return `Busy` if the budget is used up. |
| Replies in a gateway process | 64 MiB for replies over 256 KiB, plus 256 KiB for every other call | A larger reply waits until its bytes are free: its `Content-Length`, or 8 MiB if it gives none. It holds them until the node has read it. |
| Silence from a node that a client waits on | 2 seconds | The client tries the next node. One that is only slow says every half second that it is there, once per connection. |
| Quorum reads | 1,024 per partition and 64 MiB of state replies per node | Reserve space for a 16 MiB state before loading another reply. Return `Busy` if the remaining budget is smaller. |
| Calls listed for operators | 1 MiB a page, or one larger call. They share the 64 MiB of state replies. | Return `Busy` if the budget is used up. |
| Raft appends a leader sends ahead of a peer's answers | 16 per partition, of 1 MiB or one larger entry each | Wait for an answer. A heartbeat's answer lets one more go. |
| Raft read-ahead during journal sync | 32 MiB of encoded entries per follower or group installing a snapshot, plus the last whole frame (up to 64 MiB) | Drop excess entries for that group until the writer returns. Raft retries. Heartbeats and other groups on the same socket still get through. |
| TCP connections | 1,024 accepted per node | Close new ones. A node also closes its connection to a peer that has sent it nothing for 5 seconds, and dials again when it has something to send. |
| TCP application buffers | 128 MiB for input and 128 MiB for output, shared by all connections | Close a connection that cannot reserve its bytes. A client retries with the original request ID. |
| TCP snapshot streams | One incoming and one outgoing transfer per server. Each allows 256 MiB of Raft metadata plus streamed state rows. | Raft retries a lost transfer. Discard an incomplete transfer after 30 seconds of inactivity or a connection change. |

Added up from these limits, calls take at most 640 MiB in the node for requests, complete replies and
previews, and up to 8 MiB more for each gateway it is reading a reply from. A gateway process takes
about 272 MiB: 64 MiB of large replies, 64 MiB for 256 small ones, 80 MiB of buffers for 256 TLS
connections in use and 256 idle ones, and the node's whole 64 MiB of requests. All gateways together
hold at most 8 MiB of reply for each of the 1,024 calls. That is 8 GiB, which takes 128 tenants that
get only the largest replies, all at once.

TCP sends a pinned view of committed state in ordered blocks of at most 128 KiB.
The receiver checks row order, partition, UTF-8, the 16 MiB per-agent budget and
the final checksum before handing the snapshot to Raft. The receiving slot stays
occupied through durable installation. A [staged store](storage.md#peer-snapshot-recovery)
adds a 16 MiB cache and needs disk space alongside the live store. On the sender,
writes during a long transfer can retain old pages until the scan ends.

The 256 MiB metadata budget covers inboxes, bindings, retry keys, histories,
mail and open calls. Raft can keep several copies. A lagging voter still cannot
recover from a snapshot over that metadata limit. Embedded callers of
`Runtime::take_messages` or `Node::take_messages` receive self-contained messages
and retain the 256 MiB limit **including** stored values.

## Deployment boundary

The limits account for logical bytes in new work. Each partition also holds two stretches of its
log: the entries since the last compaction, and those that compaction trimmed. A stretch grows to
1 MiB or to the size of the partition's snapshot, whichever is larger. The values that these entries
wrote stay in memory as well, until the store on disk has them.

A leader keeps more of its log for a follower that it sends a snapshot, up to 256 MiB of trimmed
entries per partition, until the follower has caught up. A partition that logs more than that while
the follower copies the store sends it another snapshot. If the load stays that high, the follower
catches up only once it eases, so keep partitions small enough to copy in time. With 1 GiB of state
on [three AWS machines](measurements.md#recovery-on-three-machines) a copy took 16 s. The follower
caught up while the partition logged 12 MiB/s, and didn't at 25 MiB/s.

Process memory also includes allocator capacity,
registered agents and templates, Raft and storage copies, snapshots, transport, replay, and worker and
gateway processes. Size the deployment for those costs and measure peak resident memory under the expected
workload.

A busy server's journal takes 64 MiB on disk, or more while over 32 MiB of it is live. The file
prepared to replace it takes another 64 MiB. Running out of space for either stops the node.

The archive of trimmed entries keeps every partition's whole history unless `--keep-history GIB`
bounds it. Without a bound its disk use grows with the work done, and a full disk stops the node.
The [storage guide](storage.md#history-on-disk) says what the bound counts, and why one node should
go without it.

Pre-existing oversized data needs separate verification before upgrade. Embedded callers must
drain outbound messages, receipts and results and return worker answers. A dropped job retains
its slot until leadership changes or restart.
