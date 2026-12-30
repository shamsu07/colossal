# Linux checks

What to run on a Linux machine before you rely on it there. It takes a clean checkout, the pinned Rust toolchain, the
locked dependencies already fetched, protoc, OpenSSL and `curl` with HTTP/2, and a user without special rights.

[One script](../scripts/linux-checks.sh) notes what machine it is, builds the programs, and runs the tests below and 200
seeds of the simulation. Give each run a name of its own. What it says is in `target/linux-checks/NAME` afterwards:

```bash
cargo fetch --locked
scripts/linux-checks.sh first
```

[Three machines](measurements.md#run-it-on-three-machines) says how to measure a whole cluster.

## Supported kernels

Colossal supports Linux 6.8 and later on x86-64, with Landlock and seccomp enabled. `landlock` must be in
`/sys/kernel/security/lsm`. A machine whose workers can't lock themselves down runs no agents, and `colossal doctor`
says so. The programs in a release also need glibc 2.39 or later, as in Ubuntu 24.04 and Debian 13.

| Kernel | Package | Release 0.1.0 | Since then |
|---|---|---|---|
| 6.8.0-1076-aws | Ubuntu 24.04, `linux-image-aws-lts-24.04` | pass | not tried |
| 6.12.117+deb13-cloud-amd64 | Debian 13, `linux-image-cloud-amd64` | pass | not tried |
| 6.17.0-1020-aws | Ubuntu 24.04, `linux-image-aws-6.17` | pass | not tried |
| 7.0.0-1021-aws | Ubuntu 24.04, `linux-image-aws` | pass | pass |

All of them ran under Ubuntu 24.04 on [AWS machines](measurements.md#three-machines-on-aws). Release 0.1.0 had another
kernel, whose lock needed the same of Linux. Landlock has had what the lock needs (ABI 3) since Linux 6.2, but we
haven't tested 6.2 to 6.7. Run the script on a kernel that hasn't passed since then before you rely on it.

## The worker

`crates/worker` runs customers' code. Its tests need nothing but a supported kernel. They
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

`crates/door` speaks to people, and its lock is in `crates/lock`. This tries what a door and a gateway
may do and what they may not, each also without the lock, and then runs whole doors. `886cc56` passed on x86-64 with
Linux 7.0 and glibc 2.39. **Nobody has run it on arm64 yet.**

```bash
cargo test --release -p colossal-lock --test attempts
cargo test --release -p colossal-loader --test locked
cargo test --release -p colossal-door
```

The second also makes each system call that both are denied, with arguments that make no sense. If `bpf` alone fails
there without a lock, the kernel itself denies that one to everyone, and nothing is wrong.

## The gateway

`crates/gateway` makes the calls to models and tools. Its tests play the providers on the machine itself and never
use the network beyond it. They also need OpenSSL. They passed with those of the door.

```bash
cargo test --release -p colossal-gateway
```

## The server

Three servers on one machine, whose processes, workers and gateways are killed and frozen under load. All of
`tests/server` passed there too, with a few seconds for each test. This takes an hour, and nobody has run it on
Linux yet:

```bash
COLOSSAL_SECONDS=3600 cargo test --release --test server calls_go_out
```
