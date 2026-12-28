# Contributing

Start with the [roadmap](docs/roadmap.md) and the module guide below.

## Rights to contribute

By intentionally submitting code, examples, or documentation for inclusion in Colossal,
you offer your contribution under the [Apache License 2.0](licenses/Apache-2.0.txt), including its
patent grant in Section 3. Copyright stays with the respective rights holders.

Colossal itself is under the [Functional Source License](README.md#license), which lets only us sell it
or host it for others as a business. Your contribution becomes part of that. You can still use your own
work as you like.

Read the [Developer Certificate of Origin 1.1](https://developercertificate.org/)
and confirm it in your pull request. Only submit work you have the right to contribute.
If your employer or client owns the work, obtain any necessary permission first.
The confirmation and the information you submit will be public.

- Identify any third-party material, including copied or adapted code and assets.
  Link to the original source and license, preserve applicable notices, and describe
  your changes. Flag uncertain terms before submitting the material.

Before merging, maintainers check that each contributor has confirmed these terms
and review any third-party material. For a patch submitted outside a pull request,
record the same confirmation from the contributor in the review.

## Philosophy

- **Small, working steps.** Each change runs, has a test that proves it, and moves toward
  [the design](docs/design/kernel.md) along [the roadmap](docs/roadmap.md).
- **Simple beats clever.** Write the smallest code that solves today's problem well. Add an
  abstraction (a trait, a generic, a config option, a layer) when the second real use arrives.
- **Every line has a purpose.** If you can't say what breaks without it, delete it.
- **Correct, then measured, then fast.** A performance claim cites a number from
  [measurements](docs/measurements.md) or a benchmark.
- **Proven crates for hard, solved problems:** consensus (raft-rs), Wasm (wasmtime), storage
  (redb), HTTP and TLS (ureq, rustls), compression (zstd), checksums, randomness. Our own code for what is Colossal's: the agent model,
  replay, and what the journal holds.
- **Determinism is a rule.** Anything an agent can observe comes from the journal.

## Design

### Crates and modules

| Crate | Owns |
|---|---|
| `colossal`, in `src` | A node, its agents and their processes, in the modules below, and the two programs. |
| `colossal-core`, in `crates/core` | The rules of agents, turns, calls and money, as one state machine without I/O. |
| `colossal-log`, in `crates/log` | The Raft logs, knowing nothing of agents. `replica` drives raft-rs: what to write before what may go out, and messages, without I/O. `journal` is the one file for all of a node's logs, and the archive of what compaction trims. `journal::offline` reads a stopped node's files and never writes. |
| `colossal-store`, in `crates/store` | The core's rows on disk: what changed lately in memory, checkpoints of it, and copies for another node. Also the bytes of rows and of records, which are packed against the rows. Knows nothing of the log. |
| `colossal-worker`, in `crates/worker` | Running customers' code in the new kernel: the program of a worker, for one boundary and one start, and the pool that shares the processors between them. |
| `colossal-loader`, in `crates/loader` | Mapping the engine's compiled code, once its hash is right, and the memory that a program begins with. |
| `colossal-steps`, in `crates/steps` | Running agents' steps in the new kernel: what the engine reads of a run, the starts of programs and the files that keep them, and the core's record of what a program asked for. |
| `colossal-gateway`, in `crates/gateway` | Calls to models and tools in the new kernel: the bytes of a request and an answer, what a call costs, the program of a gateway, for one owner of keys, and the pool that hands gateways their calls. |
| `colossal-node`, in `crates/node` | One machine's part of a cluster, without threads, sockets or a clock: `log` and `state` take a record from its proposal to the rows, `work` is all that a leader has under way, `claimed` the `once` calls of this machine's gateways, `askers` who waits for an answer, `copies` the state for a machine that lags behind, `kept` what a machine that doesn't run has on its disk, and backups of it, and `past` all that ever happened on it. |
| `colossal-door`, in `crates/door` | The way in for people and programs of the new kernel: what can be asked and what comes back, and the program of a door, which speaks HTTP with everyone out there and decides nothing. |
| `colossal-lock`, in `crates/lock` | Locking a worker, gateway or door process down. |

| Module | Owns |
|---|---|
| `node` | A node's replicas, shared journal sync, read barriers and replies to peers and clients. |
| `node::server` | Serving a node over TCP with bounded socket buffers and snapshot transfers. |
| `node::auth` | Mutual TLS, peer pins, client and operator authorization, and principal-scoped retries. |
| `node::claims` | Calls that must go out at most once: sending them after their claim commits, passing their answers on, and settling those whose answers are lost. |
| `maintenance` | Checking, copying and restoring stopped nodes. |
| `runtime` | A node's replica of one partition: applies committed entries, admits input on the leader, hands agents' steps out and journals the answers, releases calls and mail. |
| `runtime::admission` | What the leader takes in, within the partition's budgets. |
| `runtime::steps` | Handing steps to workers, journaling their answers and proposing them. |
| `runtime::apply` | Applying committed records, and the snapshots of the state they build. |
| `runtime::replay` | Running a partition's history again offline, and checking that each step reproduces. |
| `agent` | One agent's queue, open invocation, and the checks on what its steps return. No I/O. |
| `worker` | Worker processes: running each tenant's steps in its own, sharing the cores fairly between tenants, and the protocol. |
| `child` | A child process spoken to in frames over its stdin and stdout, without waiting on it. |
| `worker::guest` | The Wasm ABI: compiling, instantiating, the `rt` host functions, the WASI shim. |
| `partition` | How agents are spread over Raft groups. No I/O. |
| `partition::channels` | Messages from one group to another: order, retries and credit. No I/O. |
| `record` | The encoding of what a log entry or snapshot holds (events, steps and mail), and of frames between processes. |
| `store` | Agents' state on disk, as far as the log has committed, and the snapshots that the log starts from. Knows nothing of the log. |
| `gateway` | External calls, made in a gateway process per tenant that holds the tenant's credentials. |
| `server` | A machine of the new kernel, which only `colossal-next` runs. `server` itself is the loop that tells a `colossal-node` what happened and does what it says, `server::cluster` what people hear of the machines, `server::links` the connections to the other machines, `server::live` what models say on its way to people at other machines, `server::crew` the threads that write to the disks, `server::engine` the engine, compiled once and kept, `server::workers` agents' steps on their way to a worker and back, `server::calls` agents' calls on their way to a gateway and back, `server::seal` the cluster's key, which seals tools' keys before they enter the log, `server::desk` the node's half of the door, which is a thread of its own, `server::watch` what agents do here, told to whoever asked for it at the start, `server::handle` the way in for other threads, and `server::replay` running the steps of a machine that doesn't run again. |
| `error` | `Error` and `Result`. |

The program `colossal-next`, in `src/bin/next`, is the command line of the new kernel, and becomes `colossal`.
Its `main.rs` has the table of all commands, and each has a file of its own. It runs a machine with `server`, and
talks to a cluster only over HTTP, with the types of `colossal-door`.

Files that aren't in the table say what they own in their first lines.

`maintenance` uses `node`, `record`, `store` and `colossal-log`. `node` uses `agent`, `gateway`,
`partition`, `record`, `runtime`, `store`, `worker` and `colossal-log`; `runtime` uses `agent`,
`partition`, `record`, `store`, `worker` and `colossal-log`; `worker` and `gateway` use `agent`,
`child`, `record` and `colossal-lock`; `child` uses `record`; `record` uses `agent` and `partition`;
`partition` and `store` use `agent`. `server` uses none of these, and the crates `colossal-core`,
`colossal-door`, `colossal-gateway`, `colossal-loader`, `colossal-node`, `colossal-steps`, `colossal-store` and
`colossal-worker`.
A lower module never reaches up, and a crate in `crates` never uses `colossal`. Of those crates `colossal-store`,
`colossal-node`, `colossal-worker`, `colossal-gateway` and `colossal-door` use `colossal-core`. `colossal-node` also
uses `colossal-store` and `colossal-log`, `colossal-worker`, `colossal-gateway` and `colossal-door` also use
`colossal-lock`, and `colossal-worker` also uses `colossal-loader`. `colossal-steps` uses `colossal-core`,
`colossal-node`, `colossal-worker` and
`colossal-gateway`. `agent` doesn't know that the log exists. If a change needs an arrow pointing up,
discuss the design first.

### Principles

- **Side effects live at the edges.** Agents and raft-rs do no I/O. The disk belongs to `colossal-log`
  and `store`, the network to `gateway`, worker processes to `worker`, and time, transport and
  elections to the caller. `agent` draws each step's time and seed, which the journal records. The
  logic in between is tested without mocks.
- **Agents' code runs only in locked-down workers,** and the node checks everything a worker
  returns. Retry interrupted work once on a fresh worker. Stop on repeated host failure or
  replay divergence so the accepted event survives.
- **Nodes agree by applying committed records,** and by no other path.
- **Fail-stop over guessing.** When a write may have half happened, stop and require a reopen.
- **A small public surface.** The API is what `lib.rs` re-exports. Everything else is `pub(crate)`,
  or `pub(super)` when only the parent uses it.
- **Types carry meaning where it is cheap:** newtypes for ids we own (`AgentId`, `CallId`), and
  enums for states and records.
- **A thing with states is an enum.** Its transitions live in one place, and an impossible one is an
  error or can't be written. State its invariants once, and check them in tests after every
  transition.

### Patterns

We use:

- Sans-I/O cores the caller drives (`Runtime`, `Replica`, `Node`).
- Exhaustive `match` on our own enums, with no `_ =>`, so a new variant shows every place to
  update.
- Plain structs with public fields when there is no invariant (`Call`); private fields behind
  methods when there is (`Runtime`).
- Closures to pass data up without a lower module knowing our types (`Agent::advance`).
- `new` for construction, `open` for things on disk, `Default` for an obvious empty value.

We avoid, until a real need shows up:

- Traits with one implementation, builders for small structs, and generics "for flexibility".
- Global state, `Arc<Mutex<_>>`, threads and async. There are three exceptions: a
  gateway process makes each call on a thread of its own, since `ureq` blocks and a call mostly
  waits, a node syncs its journal on a few writer threads and its checkpoints on another, so
  that its loop and other commits go on meanwhile, and a door serves everyone with async on one
  thread, since thousands of people wait at once.
- Macros where a function works.
- `unsafe` in the host's crates, where it is forbidden. The one exception is `crates/loader`, with a call that
  maps compiled code and one that maps a program's memory. Guests use it only at the FFI boundary.

## Rust conventions

We follow the [API Guidelines](https://rust-lang.github.io/api-guidelines/), the
[Style Guide](https://doc.rust-lang.org/style-guide/) and
[RFC 430](https://rust-lang.github.io/rfcs/0430-finalizing-naming-conventions.html) naming.

- **Formatting:** `cargo fmt` with its defaults.
- **Lints:** the root `Cargo.toml` sets Clippy's pedantic group and a few more lints for every crate,
  and CI denies warnings. To silence a lint, use `#[expect(lint, reason = "...")]` on the smallest
  item.
- **Limits:** a function has at most 60 lines, 5 arguments and a cognitive complexity of 20. Clippy
  checks them, with the numbers in `clippy.toml`. Code that step 3 of the roadmap replaces is
  marked as an exception. New code never is.
- **Naming:**
  - Acronyms are words: `Http`, `Wasm`, `Id`.
  - Getters have no `get_`, conversions are `as_`/`to_`/`into_`, predicates are
    `is_`/`has_`/`can_`, and methods that drain are `take_`.
  - Use whole words (`message`, `index`), except universal ones (`id`, `len`, `ptr`). Name locals
    after their type.
  - Name a test for the behaviour it proves: `restart_while_waiting_loses_nothing`.
- **Imports:** `std`, then external crates, then `crate` and `super`, separated by blank lines. No
  globs, except `use super::*` in tests.
- **Errors:**
  - Library code returns `crate::Result`. `Error` has a variant for each thing a caller would do
    differently. Failures the caller can only report carry their source (`Io`, `Raft`,
    `Http`).
  - `wasmtime::Result` appears only in `worker::guest`, where wasmtime requires it.
  - Messages are lowercase, with no trailing period, and name the thing: `no agent 7`.
  - `unwrap`, `expect` and `assert!` are for broken invariants only, never for input, I/O or peer
    messages. An `expect` states the invariant. Only tests may `unwrap`.
- **Numbers:** no lossy `as` casts. Use `try_from`, or a type that fits.

### Files

- A file covers one subject and can be read in one sitting: at most 500 lines with its tests, which
  `scripts/check-lengths.sh` checks. Split a longer one where its subject divides, not at a line
  count.
- A module's file holds its main type and what others call. Its parts go in a directory of the same
  name: `runtime.rs` and `runtime/steps.rs`.
- When tests outgrow the code they test, move them to a `tests.rs` beside it.
- Look for a helper before writing one. Move it to the lowest module that all its callers use.

## TypeScript conventions

The library for agents, its bundler and the client for apps are in [`sdk`](sdk/README.md). The rules above hold there too, and these:

- Biome formats and lints with its defaults, two spaces and 120 columns. `tsc` checks types with `strict`.
- ES modules only, and no `any` where `unknown` does. The library itself uses no packages.
- What an author sees has one line of documentation, and a type that a wrong use breaks.
  `test/types.ts` has the uses that must not compile.
- Tests run with `node --test`. Those of the library run it in the engine, in `test/world.ts`, which throws the
  program away at every wait. Those of the client have a made-up `fetch`, and in `test/cluster` three real
  machines, which `tests/server` starts and kills.

## Comments and docs

Write for a reader who knows Rust and has the design open.

- Each module opens with a few `//!` lines: what it owns, and the rule a reader must not break.
- A `///` doc is for a contract the name and signature don't show: what an error means, ordering,
  what persists. Most private items need none.
- A comment says why: an invariant, a reason, a trade-off, or a section of the design (`kernel.md`, 3.3).
  It never says what the next line does, and never tells the history of a change.
- Rename or restructure before you explain. No comment beats a stale one.

## Tests

- A behaviour change comes with a test that fails without it.
- Unit tests sit beside the code in `mod tests`. Shared helpers live in `src/testing.rs`, and what
  other crates' tests need from `colossal-log` is behind its `faults` feature.
- Tests that run agents need the worker program, which only integration tests can find, so they
  live in `tests/runtime`.
- Keep tests deterministic and local. Use seeded faults and bounded waits. Only the ignored
  load benchmark and `how_long_messages_take` accept operator-supplied addresses. See the procedures for three machines
  with [0.1.0](docs/measurements.md#three-machine-procedure) and with
  [the new kernel](docs/measurements.md#three-machines-with-the-new-kernel).
- `tests/runtime/simulation.rs` runs nodes on a simulated network that loses, repeats and delays
  messages, cuts nodes off and crashes them, as FoundationDB and TigerBeetle test theirs. It checks
  safety after every tick and liveness once the faults stop. A failure names its seed:
  `COLOSSAL_SEED=7 cargo test simulation` runs that seed again, and `COLOSSAL_SEEDS=200` runs more.
- `crates/node/tests/simulation` does the same with three whole machines of the new kernel, their
  disks, gateways and people. It takes the same variables.
- `tests/server` runs servers of the new kernel as programs of their own, on real disks and sockets, and
  kills and freezes them, their workers, gateways and doors under load. `COLOSSAL_SECONDS=3600 cargo test --test server freeze`
  does so for an hour. What happens when is seeded, but how the programs take it is up to the machine. It is
  a program of its own too, which takes nothing but a part of a test's name.
- `tests/commands` uses the command line as people do, with real machines. Each example of `--help` runs there. It
  needs the programs of the whole workspace, so `cargo build --workspace` comes first if you run it alone. What
  [the guide for newcomers](docs/start.md) says to type runs there too.
- For `colossal-log`, `colossal-store`, `colossal-node`, `runtime`, `agent`, `worker` and `node`, break the code on
  purpose once and check that a test catches it.
- `cargo test --release cost -- --ignored --nocapture` measures cost, and
  `cargo test --release --test runtime load::load -- --ignored --exact --nocapture` runs the load
  test. Update `docs/measurements.md` when the numbers move.

## Dependencies

- Add a crate for a hard problem it solves well. Check its upkeep, its dependency tree, its license
  (permissive, such as MIT or Apache-2.0) and its use of `unsafe`, and say why in the commit.
- Turn off default features and enable only what we use.
- `Cargo.lock` is committed.

## Releases

[`scripts/package.sh`](scripts/package.sh) builds the Linux programs and packs them with
[LICENSE](LICENSE), [NOTICE](NOTICE) and the licenses of the agent, the crates and the Rust library in them.
The [release workflow](.github/workflows/release.yml) runs it.

1. Set the version in `Cargo.toml` and in the README's download, and give it a section in the
   [changelog](CHANGELOG.md). That section becomes the release's text, so its links name the tag.
2. Review the licenses that changed since the last release: `licenses/crates.txt` in the package lists
   them all. Check what a crate brings along, such as C code and data, and the
   [counter Wasm module](build.rs), which has its own lockfile. Say in the pull request what you found.
   A package with the rhino needs the [logo terms](README.md#license).
3. Once `main` has passed CI, push the tag, such as `v0.1.0`. The workflow runs the demo from the
   package and drafts the release. Read the draft, then publish it.

## Workflow

Building needs the toolchain that `rust-toolchain.toml` pins, a C/C++ toolchain and `protoc`.
The authentication tests use the `openssl` command to generate disposable certificates, and the tests of
`crates/door` and `tests/server` also use `curl` with HTTP/2.
Run these checks before pushing.

```sh
scripts/check-lengths.sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo clippy --package colossal-worker --bins -- -D warnings
cargo test
```

If you change `engine/`, `crates/worker`, `crates/loader` or `crates/steps`, also build the engine and run the agents in it.
The build needs Node.js 24. [Its README](engine/README.md) says what each step makes.

```sh
cd engine
quickjs/build.sh && npm ci --ignore-scripts && node rig/strangers/fetch.js && node build.js
(cd rig && cargo clippy --all-targets -- -D warnings && cargo test --release)
(cd ../sdk && npm ci --ignore-scripts)
cargo test --release --package colossal-worker --test pool javascript:: -- --ignored
cargo test --release --package colossal --lib server::engine -- --ignored
cargo test --release --package colossal --test server javascript
(cd ../sdk && npm run build)
cargo build --release --workspace --bins
cargo test --release --package colossal --test commands libraries -- --ignored
```

`engine/rig` is a workspace of its own, so the checks above don't see it. If you change `crates/core` or
`crates/steps`, run its clippy at least, which needs no engine:

```sh
cd engine/rig && cargo clippy --all-targets -- -D warnings
```

If you change `engine/` or `sdk/`, check the library in the engine that you built:

```sh
cd sdk
npm ci --ignore-scripts && npm run check && npm test
```

CI runs these on pull requests and pushes to `main`, along with checks of the counter agent and
longer recovery and simulation tests.

- **One logical change per commit.** The tree builds and passes at every commit.
- **Commit messages:** subjects are `type: summary` (`feat`, `fix`, `refactor`, `docs`, `test`,
  `chore`), imperative and lowercase. The body says why.
- **Docs move with the code:** module docs, the roadmap and the measurements.
