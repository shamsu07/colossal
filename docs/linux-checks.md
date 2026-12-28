# Linux checks

The [runner](../scripts/linux-checks.sh) executes on the current host only. Use three
disposable Linux machines with independent durable storage and a private network.
Use a fourth load host or place the client on node 3 and keep it online throughout
the crash drill. Use the same placement across trials. Separate IP addresses
alone cannot establish independent failure domains.

Use a clean checkout of the same commit on each host. Install Bash, the pinned
Rust toolchain and Wasm target, the cached locked dependencies, protoc, OpenSSL,
Git, coreutils, util-linux and procps. The test account must be unprivileged and
able to run workers on a [supported kernel](#supported-kernels) and to open loopback sockets. Run
commands from the repository root. Keep the checkout on the drive being measured.
Use a short absolute checkout path so the Unix socket isolation drill fits.

Provision [mutual TLS](transport.md) before testing. Place the node identity on
each node under `target/tls/node`. On the load host, give each tenant its own
client principal and directory. The wrapper accepts IPv4 addresses in node ID
order and checks for distinct addresses. Replace the example addresses and
network description below.

## Supported kernels

Colossal supports Linux 6.8 and later on x86-64, with Landlock and seccomp enabled. `landlock` must be in
`/sys/kernel/security/lsm`. A worker that can't lock itself down stops its node. The programs in a
release also need glibc 2.39 or later, as in Ubuntu 24.04 and Debian 13.

| Kernel | Package | Preflight and all integration tests |
|---|---|---|
| 6.8.0-1076-aws | Ubuntu 24.04, `linux-image-aws-lts-24.04` | pass |
| 6.12.117+deb13-cloud-amd64 | Debian 13, `linux-image-cloud-amd64` | pass |
| 6.17.0-1020-aws | Ubuntu 24.04, `linux-image-aws-6.17` | pass |
| 7.0.0-1021-aws | Ubuntu 24.04, `linux-image-aws` | pass |

All four ran under Ubuntu 24.04 on the [AWS machines](measurements.md#three-machines-on-aws), at
`0f46b34`. In the isolation drills, native code in a worker tries to open the journal, use the network,
reach a Unix socket of the host and signal the node. A gateway tries the same, but for the network,
which it may use. Landlock has had what the sandbox needs (ABI 3) since Linux 6.2, but we haven't
tested 6.2 to 6.7. Run the preflight below on a kernel that isn't listed before you rely on it.

## The new worker

`crates/worker` runs customers' code in the new kernel. Its tests need nothing but a supported kernel. They
try to break the lock from inside, play workers that somebody has taken over, and run harmful agents next
to good ones.

```bash
cargo test --release -p colossal-lock -p colossal-loader
COLOSSAL_ROUNDS=1000 cargo test --release -p colossal-worker
```

Once [the engine is built](../engine/README.md), they also run harmful JavaScript and measure
[what a worker costs](measurements.md#cost-of-a-worker). The pool keeps a connection to each worker open, so
2,000 of them need more open files than most systems allow at first. Without that, the test ends with `NotRun`.

```bash
ulimit -n 65536
export COLOSSAL_WORKERS=2000
cargo test --release -p colossal-worker --test pool -- --ignored --nocapture --test-threads 1
```

The system ends a worker at any system call that isn't on [the list](../crates/lock/src/linux/filter.rs), which
its node reports as `signal: 31 (SIGSYS)`. A new wasmtime, C library or Rust may call something else. To see
what workers call after they have locked themselves down, and so what the list has too much or too little of:

```bash
mkdir -p target/calls
cargo test --release -p colossal-worker --test pool --no-run
strace --follow-forks --output-separately --output target/calls/of \
    cargo test --release -p colossal-worker --test pool
sed --quiet --separate '/SECCOMP_SET_MODE_FILTER/,$ s/(.*//p' target/calls/of.* | sort | uniq --count
```

A worker's limit on memory counts what it may write to, and how many addresses it uses. What the kernel keeps
for each separate mapping isn't in either: 244 bytes on Linux 7.0 on arm64. That is 16 MB for a worker that
somebody has taken over, with the kernel's own limit of 65,530 mappings. Ubuntu 24.04 raises that limit to
1,048,576, so set it back on a machine that runs customers' code:

```bash
sudo sysctl vm.max_map_count=65530
```

## The door

`crates/door` speaks to people in the new kernel, and its lock is in `crates/lock`. This tries what a door and a gateway
may do and what they may not, each also without the lock, and then runs whole doors. `886cc56` passed on x86-64 with
Linux 7.0 and glibc 2.39. **Nobody has run it on arm64 yet.**

```bash
cargo test --release -p colossal-lock --test attempts
cargo test --release -p colossal-loader --test locked
cargo test --release -p colossal-door
```

The second also makes each system call that both are denied, with arguments that make no sense. If `bpf` alone fails
there without a lock, the kernel itself denies that one to everyone, and nothing is wrong.

## The new gateway

`crates/gateway` makes the calls of the new kernel. Its tests play the providers on the machine itself and never
use the network beyond it. They also need OpenSSL. They passed with those of the door.

```bash
cargo test --release -p colossal-gateway
```

## The new server

Three servers on one machine, whose processes, workers and gateways are killed and frozen under load. All of
`tests/server` passed there too, with a few seconds for each test. The tests open more files than Ubuntu allows
at first. This takes an hour, and nobody has run it on Linux yet:

```bash
ulimit -n 65536
COLOSSAL_SECONDS=3600 cargo test --release --test server calls_go_out
```

## One trial

Choose a **fresh RUN on every trial**, including repeats and depth changes.
Use the same name on all participating hosts. Run the following on each,
including the client. A colocated client shares that node's preflight.

```bash
export RUN=d0-trial1 DEPTH=0 TENANTS=1
export COLOSSAL_LOAD_NODES=192.0.2.10:9000,192.0.2.11:9000,192.0.2.12:9000
export COLOSSAL_TEST_NETWORK='10 GbE on one switch, load client on node 3'
export COLOSSAL_SEEDS=20
scripts/linux-checks.sh preflight "$RUN"
```

Preflight records hostname, boot time, CPU, memory, kernel, filesystem, storage
and build metadata. It runs the isolation, authentication and seeded fault
tests, those of the new crates and the new server, builds the release binaries
and exports the workload. A separate
three-voter test restores local copies on this filesystem and checks
authenticated retries and mail across partitions. The runner checks
for changes to tracked sources and verifies the same hostname, revision and
artifact hashes before each operation. Compare the revisions, hardware
descriptions, clean Git status and generated Wasm hashes across hosts. Keep all
failed attempts. A failed drill or unavailable sandbox is a failed preflight.
The simulation uses consecutive seeds starting at zero. Increase
`COLOSSAL_SEEDS` to 200 for the extended run. The load harness uses consecutive
per-agent sequences and a wall-clock deadline.

On each node, set its own `NODE_ID` to 1, 2 or 3 and run the server in the
foreground. Preserve the same ID, keys, topology and storage for recovery.

```bash
export NODE_ID=1 COLOSSAL_NODE_TLS=target/tls/node
scripts/linux-checks.sh start "$RUN" "$NODE_ID" "$DEPTH" "$TENANTS"
```

On the load host, in a shell with the same trial environment, run the following
once all three servers are up. The first 64 inputs prepare agents before the
timed batches. The harness verifies the sequences, counts and final values.

```bash
export COLOSSAL_LOAD_TLS=target/tls/client-1
scripts/linux-checks.sh load "$RUN" "$DEPTH" "$TENANTS"
```

## Matrix and sustained load

Use three fresh trials at depth 0 and three at depth 3, representing one and
eight partitions. Leave `COLOSSAL_LOAD_CLIENTS`, `COLOSSAL_LOAD_SECONDS`,
`COLOSSAL_LOAD_ROUNDS` and `COLOSSAL_LOAD_WARM` unset for the baseline. This
runs 1, 4, 16 and 64 clients in order for five seconds each. Record all
acknowledgement rates, p50, p99 and elapsed time through verification. The
client prints the acknowledgement statistics before it verifies execution.
Input can arrive faster than agents run. A client that gets `Busy` sends the
same request again after 1 ms, then after twice as long each time, up to 100 ms.
Its latency includes the wait. The line ends with how often that happened.
A missing verification line means the batch is incomplete. The second line
reports verified inputs per second and time after the acknowledgements.
This interval includes reporting, drain, quorum reads and, for the final
batch, syncing the client's count manifest. For a combined rate, divide
total timed inputs by total seconds through verification. Compare
against the [targets](measurements.md#commit-latency). For separate warm-connection trials, set
`COLOSSAL_LOAD_WARM=1` on the client and label those results.

Events are 10 to 13 bytes. Set `COLOSSAL_LOAD_BYTES` on the client, up to 1048576,
to pad them. Each agent keeps its last event, so its state grows with it. Use the
same value for `load` and `verify`.

For a mixed-tenant run, repeat preflight and start on fresh storage with
`RUN=mixed-d3-trial1`, `DEPTH=3` and `TENANTS=2`. The 1,000 agent IDs alternate
between tenants 1 and 2. On the load host use the following settings for ten
one-minute batches. Each batch drains and verifies before the next begins.
A steady stream without intervening drains needs one longer batch.

```bash
export COLOSSAL_LOAD_TLS=target/tls/client-1,target/tls/client-2
export COLOSSAL_LOAD_CLIENTS=64 COLOSSAL_LOAD_SECONDS=60 COLOSSAL_LOAD_ROUNDS=10
scripts/linux-checks.sh load "$RUN" "$DEPTH" "$TENANTS"
```

## Memory under load

Run the server and its children in a dedicated cgroup v2 on each test machine.
Record the configured memory ceiling, the initial and final `memory.events`,
and `memory.peak` for that cgroup. Sample `memory.current` during each batch and
after drain. Keep the load generator in a separate cgroup. Include worker and gateway
processes in the server group. Report the test as incomplete if those measurements
are unavailable. The cgroup totals include filesystem cache. Sample the resident
set size of each process in the group separately, keeping timestamps and
process IDs. Summing RSS can count shared pages more than once. Check for
OOM kills, growing post-drain usage, client timeouts or unexplained stalls.

For a separate instrumented trial, set `export COLOSSAL_QUEUE_SAMPLES=1` on each
node before `start` and `restart`. The TCP server samples once per ten 100 ms
ticks. Each `queue` line in the node log includes Unix milliseconds, node ID,
partition, serving status and charged bytes for inboxes, parked records and
mail. Keep clocks synchronized. Compare each partition's serving replica over
time, including after drain. Do not add replicas together. Leaders can include
speculative work, so these samples cannot establish exact committed counts.
Use the client's final quorum reads for that. Missing samples leave the
queue-growth check open. Leave sampling off in baseline trials because writes
to the log can delay a tick.

Set `COLOSSAL_SYNC_SAMPLES=1` for a separate journal timing trial. Each node
requests a report every ten ticks. If a batch is still in flight, the report
waits for the writer to return. Totals reset after each report. `bytes`
counts new journal bytes, with the gaps between batches, and `appends` counts batches.
`append_us` is the time to encode them. `syncs` counts shared durability operations
across partitions. `sync_us` and `max_sync_us` measure their total and longest
elapsed times, including any `rewrites` and zeros added to the file. Up to three run at
once, so the total can exceed the time between reports. These timings
exclude the state store and the archive, whose syncs for each of the `compactions`
run on another thread.
Use the actual interval between timestamps when comparing busy time. Compare
sync counts per node against verified inputs over the same window. A quorum
commit can involve a sync on every replica.

The accompanying `progress` line counts poll turns that found the writer still
busy (`pending_polls`). `max_writer_us` measures the longest interval from
submission through observing completion. It includes journal I/O, moving installed
stores into place and scheduling delay. The TCP loop can process other events during that
interval.

For sends and grants, the server times accepted requests from the moment it
registers a receipt to collection of the committed reply. This includes waiting
for earlier batches and local application. It excludes network round trips,
request decoding, admission checks and delivery of the reply. Retry hits can
share an earlier commit. `committed` counts timed receipts, with ambiguous
outcomes counted separately under `unknown`. The four `le_*us` fields count
committed receipts at or below each target. Sum each field over the
same windows and nodes before dividing by the total committed count. For
example, a cloud trial needs at least 50% within 1,500 µs and 99% within 4,000 µs.
Use this diagnostic alongside the uninstrumented client percentiles. Keep
warm-up, faults and drain separate when comparing windows.

Run separate recovery trials with stored values well above 256 MiB and with
inboxes and histories near the [metadata limit](limits.md). Stop one follower,
compact past its last index, bring it back and require it in a quorum for fresh
writes. Restart the recovered voter and check every value. Record the encoded
metadata and state sizes separately, peak RSS, disk use on both peers, recovery
time and final state. The [local trial](measurements.md#large-state)
covers one host. Repeat with the deployment's actual disks and network.

## Loss of a machine

Use a separate fresh trial. Keep a timestamped operator log of host identity,
quorum availability, fault injection, fencing, restart and verification.
The runner never controls power or replaces a disk.

1. Keep the client's `target/linux-checks/$RUN/client` on storage independent of
   the victim. After the final batch the harness syncs a manifest of all 1,000
   counts, including idle agents, before its final quorum verification. Wait for
   `load` to finish and check that `counts` and `counts.sha256` exist. Stop
   sending new work so the expected values remain meaningful.
2. With the test operator's authorization, abruptly power off one disposable
   node through the lab's management plane. Fence it and confirm it cannot
   write or contact peers. Keep the other two running. Record the actual
   power-loss method. A process kill exercises a different failure mode.
3. Run the following on the client while the machine is down.

   ```bash
   scripts/linux-checks.sh verify "$RUN" "$DEPTH" "$TENANTS"
   ```

4. Bring back the same machine and disk. Confirm there is no second process
   with this identity. Restore its original environment and rejoin with
   `restart`. This requires its original journal and unchanged topology. Retain
   the original trial directory and skip preflight on the recovered node.

   ```bash
   scripts/linux-checks.sh restart "$RUN" "$NODE_ID" "$DEPTH" "$TENANTS"
   ```

   Compare the start and restart boot times in `node-$NODE_ID.log` with the
   management plane's power events. Boot times alone cannot prove a power cut.

5. Verify again. Then, once the recovered machine is available, fence the
   other non-client host and repeat verification. This quorum must include
   the recovered node. Restore the second host with its own original ID and
   verify with all three online. Never deliberately remove both peers at once.

The standard drill checks committed, drained work. In a separate trial, inject
a loss during the sustained run while the client and a quorum remain online.
Preserve failures and any captured manifest. A missing or truncated manifest
does not establish recovery. A successful later verification does not erase
an earlier timeout. This drill tests recovery with the original disk. Exercise
[backup restoration](storage.md) separately for permanent disk loss.

Archive each host's logs from `target/linux-checks/$RUN` with the operator timeline.
Include the client topology, counts, checksums and every verification log.
Exclude private keys, data directories and sensitive host details from public
reports. Report all trials, including failures and placement differences.
