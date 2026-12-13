# Kernel admission and execution limits

Each partition keeps its own counters. A busy partition cannot borrow another partition's
allowance. Multiply each partition limit by the number of partitions on a node. For example,
eight partitions can hold 512 MiB of charged events and mail across all tenants.

| Scope | Allowance | At capacity |
| --- | ---: | --- |
| One tenant in one partition | 16 MiB for inboxes and held mail, including 32 bytes per message | Client input gets `Busy`. An agent message can bounce. |
| All inboxes, parked records and outbound mail in a partition | 64 MiB, including 128 bytes per message | New client input stops at 48 MiB. Incoming mail that cannot fit gets no acknowledgement and retries. |
| Outstanding invocation histories in a partition | 64 MiB | A step asking to wait beyond this budget fails before its call is released. |
| Delivered results awaiting continuation in a partition | 32 MiB | Retry the same result after running ready work. The server retains busy responses and pauses new gateway dispatch for that partition. Retained calls count toward the shared 256 slots and 64 MiB request budget. |
| Jobs handed out by a partition | 16 jobs and 128 MiB of charged inputs | Further jobs stay ready. A new job needs 64 MiB of headroom before loading state. |
| Uncommitted records in a partition | 64 MiB admission threshold | New input and job starts pause. Already running steps, responses and reconciliation markers can add bytes beyond this threshold. |
| Capability grants in a partition | 100,000 | A fresh grant gets `Busy`. Existing keyed retries keep their handles while in the retry window. There is no revocation yet. |
| Worker processes per pool | Up to 16 running, up to twice the running limit including idle processes | At most one additional wave waits. |

A proposal splits into entries between operations after 32 MiB. An invocation step and
all messages it sends stay in one entry. Each entry releases its own effects and receipts
only after commitment. A deposed leader drops its speculation, rebuilding counters from
the committed log and snapshot.

## One invocation

An invocation may retain at most 63 waits and 16 MiB of history. A wait costs 128 bytes
plus its input result and each output's payload plus 64 bytes. Step 64 must finish.
The final state can occupy 16 MiB, counting each distinct key and value plus 64 bytes.
Repeated writes to one key count once in final state. These limits leave room in a 64 MiB
worker request for the event, all earlier waits and an 8 MiB call result.

If a step would exhaust history or emit more mail than the partition can retain, the
leader records the rejected answer as record kind 18. Replay verifies the answer even
when replaying a single agent. Every replica discards the invocation's staged writes,
consumes its event and skips that step's effects. State overflow fails the invocation
before accepting the final step. Calls or messages released by previous committed steps
remain effective. A committed input receipt alone cannot establish that an invocation
succeeded. A binary that predates kind 18 cannot read a log containing it.

## Deployment boundary

The limits account for logical bytes in new work. Process memory also includes allocator
capacity, registered agents and templates, Raft and storage copies, snapshots, transport,
replay and worker processes. Size the deployment for those costs and measure peak resident
memory under the expected workload. Pre-existing oversized data needs separate verification
before upgrade. Embedded callers must drain outbound messages, receipts and results and
return worker answers. A dropped job retains its slot until leadership changes or restart.
