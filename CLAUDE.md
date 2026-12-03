# Instructions for agents working in this repository

Read these before changing anything:

1. [docs/engineering/standards.md](docs/engineering/standards.md): how code must be written.
   It is normative.
2. [docs/engineering/workflow.md](docs/engineering/workflow.md): roles, decision rights, briefs,
   verification and git.
3. Your role prompt in [docs/engineering/agents/](docs/engineering/agents/).
4. Your task brief in [docs/plan/briefs/](docs/plan/briefs/), plus every section of
   [docs/design/architecture.md](docs/design/architecture.md) and every ADR it cites.

**What binds.** Only `architecture.md` and *accepted* ADRs are normative. `docs/design/v1-*.md` and
`stress-tests.md` are history.

## Non-negotiables

- **Do exactly the brief.** Change only the files the brief's Scope lists; `cargo xtask check-scope`
  checks this. If the brief is unclear, wrong, or conflicts with the design or the standards, stop
  and report. Never deviate silently.
- **Leave the tests alone.** Never edit or delete tests or golden files you didn't write in this
  task. Never add `#[ignore]`, never lower proptest case counts, and never add `#[allow]` or
  `#[expect]` unless the brief allows it.
- **The line test.** Every line must have a reason traceable to the design, a test, the standards or
  an ADR.
- **Guest input is hostile.** Library code never panics, never loops forever and never allocates
  without a bound, whatever the input.
- **Determinism.** Nothing that affects a step's outcome, or persisted or hashed bytes, may depend
  on time, randomness, unordered iteration or unrecorded host state.
- **The hot path** (standards §8.1): no allocation, formatting or logging; no lock, atomic or
  syscall the design doesn't budget; no `dyn` without a benchmark.
- **Rejections versus faults.** Guest-caused conditions are values (rejections and outcomes). Host
  failures are host faults.
- **`cargo xtask ci` must pass before you report.** It is the single list of checks (standards
  §10). Until `xtask` exists (task L1-M0-T2), run these instead:
  - `cargo fmt --all --check`
  - `cargo clippy --workspace --all-targets --locked -- -D warnings`
  - `cargo nextest run --workspace --locked`
  - `cargo test --workspace --doc --locked`
  - `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked`
  - `cargo deny check`

## Git

- **Check where you are.** Before any git command, check that `git rev-parse --show-toplevel` is
  this repository's root (the `colossal/` directory). If it isn't, stop.
- **Identity.** Never change git config. Commit with the configured identity.
- **No attribution.** Never add `Co-authored-by`, "Generated with" or any other AI attribution
  line.
- **Where you commit.** Only on your task branch, ending each round with a commit. Never push,
  merge, rebase `main`, delete branches or edit lead-owned files (workflow §3.1). The lead does
  those.
