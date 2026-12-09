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
| 9 | **Isolation.** Untrusted agents run in separate processes per tenant; the trusted part holds the journal and keys. Agents reach each other only through capabilities, not by id. | Done. Agents run in a worker process per tenant, locked down with Landlock and seccomp on Linux and the system sandbox on macOS. A drill run inside a worker can neither open the journal nor reach the network, and a step that sends through a handle its agent doesn't hold fails. |
| 10 | **Scale-out and operations.** Partitions across nodes, memory tiers, admission limits, replay-based debugging. | A multi-node load test on named hardware. |

Later review items (channel retirement, attestation base, archive retention, key scoping, signed
results) are picked up when the code they apply to exists. Stage 8 settled the Raft barrier after
election (review 2.2): a new leader serves only once it has committed an entry of its own term.
Channel retirement waits for stage 10: all agents still share one Raft group, so a message and its
delivery are one write, and there are no channels to retire. Signed results wait until the
gateway runs apart from the node that trusts its answers; stage 9 kept the gateway and its keys in
the node.

Stage 8 runs the nodes in one process. Raft is [raft-rs](https://github.com/tikv/raft-rs), the
library TiKV runs on; it does no I/O, so our journal stores its log and the caller carries its
messages. The caller also ticks the leader's clock and decides when a node campaigns, as the
design's controller would; a network between machines comes with stage 10. Until then, two
simplifications stand. The whole log stays in memory and is applied again after a restart, with no
snapshots. And the sender of an event isn't told when it commits, so an event sent to a leader that
dies first can be lost.

Stage 9 sends a worker one step at a time, with the agent's state and the invocation's steps so
far, and takes the answer only as the reply to that step. Everything in it is checked as untrusted
input, and a worker that dies or answers nonsense fails the step, as a trap would. Four gaps
remain. A worker that stops reading or answering stalls the node; the design's broker rings, with
timeouts, come with stage 10. On Linux, a worker can still signal other processes of its user, so
a compromised one could kill the node or another tenant's worker; Landlock's signal scoping
(Linux 6.12) or a user per tenant closes that. There is one worker per tenant rather than per core
and trust domain, with none of the cache flushes between domains that L1-D7 asks for. And macOS's
sandbox comes from `sandbox-exec`, which Apple deprecates but still ships; production targets
Linux.

The journal file stays our own: one Raft group needs little from it. When stage 10 puts many
groups on one machine, they should share one write-ahead log, and TiKV's raft-engine, which is
built for that, is the first candidate.

Python agents come later, together with snapshots. Stage 7 showed that a language runtime's
start-up, not its steps, is what costs: Go's is about 85 µs and 1.4 MiB per fresh instance, and
CPython's is expected to be larger. Starting instances from a snapshot taken after start-up is the
design's answer, and a Python agent on snapshots is where its biggest open question, G1.4, gets
settled.
