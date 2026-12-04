# Engineering Standards

These standards bind every line of code in this repository, whether a person or an agent wrote it.
They are **normative**. The key words MUST, MUST NOT, SHOULD and MAY are used as in RFC 2119. A
change that breaks a MUST does not merge.

A deviation needs an Architecture Decision Record (ADR, `docs/adr/`), accepted by the maintainer,
that names the rule, the reason and the scope of the exception. A code comment, a brief or a PR
description cannot grant one.

How work moves through the repository is in [workflow.md](workflow.md). What we are building is in
[../design/architecture.md](../design/architecture.md). That document is called *the design* below,
and its decision IDs (L1-D4 and so on) *design IDs*.

---

## 1. What we optimize for

In priority order:

1. **Correctness, including determinism.** A wrong answer is worse than a slow one. Hidden
   non-determinism is a correctness bug.
2. **Security.** Every byte that comes from a guest is hostile.
3. **Speed and lightness.** These are product requirements. They are measured (section 8), never
   assumed.
4. **Clarity and changeability.** The design is still theoretical and will change. Code MUST be easy
   to read, easy to delete and easy to extend at the seams the design names.

The following MUST NOT be optimized at the expense of the four above: speed of writing code,
cleverness, generality nobody asked for, or matching what other projects do.

### Simplicity first

This is the strictest rule in this document. Only correctness and security outrank it.

1. **Start with the simplest code** that meets the contract and these standards, and nothing more.
2. **Raise the bar only on evidence.** That means a failing test, a real defect, a measured cost,
   or a design requirement. "It might happen" is not evidence.
3. **Every rule, check, type, branch, option and abstraction must prevent a concrete, realistic
   failure** that someone can name, given the code's actual inputs. If nobody can name one, delete
   it.
4. **Prefer deleting code to adding it.** Of two designs that meet the contract, choose the one with
   fewer lines and fewer concepts.
5. **Repository tooling (xtask, CI) meets the same bar.** It automates a check only when review would
   otherwise miss it. Its inputs are our own reviewed files, not hostile ones.
6. **Every brief sets a budget of production lines.** Going over it is a Blocker, unless the lead
   raised the budget in writing before coding started.

### The line test

Every line MUST answer "why does this exist?" with a reason traceable to:

- the design;
- a test;
- these standards; or
- an accepted ADR.

Code that fails the line test is deleted, not commented out. This covers:

- speculative features;
- "just in case" options;
- unused parameters;
- dead branches;
- duplicate helpers.

---

## 2. Toolchain

| Item | Rule |
| --- | --- |
| Language | Rust, stable channel, with no `#![feature]` anywhere. |
| Edition | 2024. |
| Version pin | `rust-toolchain.toml` pins an exact stable release, plus the components and targets the repo needs. Bumping it is its own PR. `[workspace.package] rust-version` matches the pin. |
| Nightly | Nightly never builds shipped code. A dated nightly, pinned in `fuzz/rust-toolchain.toml`, runs only `cargo fuzz`, `cargo miri`, and the rustdoc JSON generation behind `cargo public-api`. `xtask` invokes it with an explicit `+nightly-YYYY-MM-DD`. Bumping it is its own PR. |
| Workspace | `[workspace] resolver = "3"`. Every crate sets `publish = false` until a release ADR says otherwise. |
| Lockfile | `Cargo.lock` is committed. Every cargo command in CI passes `--locked`. |
| Build tooling | `cargo xtask`, written in Rust. No Makefiles, and no shell scripts outside `.github/`. |
| Formatting | `rustfmt` with the repo's `rustfmt.toml`, stable options only. Formatting is never discussed in review: the tool decides. |
| Tests | `cargo nextest`, with `retries = 0`. Doc tests run through `cargo test --doc`. |
| Supply chain | `cargo deny` checks licenses, advisories, bans and sources. Only crates.io is allowed as a source. `cargo machete` finds unused dependencies. |
| Spelling | `typos`, across code and docs. |

### 2.1 Lints

The root `Cargo.toml` holds **this table, as written**. Every crate sets `[lints] workspace = true`,
and no crate MAY replace the table. Adding or relaxing a lint needs an ADR.

```toml
[workspace.lints.rust]
rust_2018_idioms = { level = "deny", priority = -1 }
unsafe_code = "deny"                    # §7.2: allowlisted modules only
missing_docs = "deny"
missing_debug_implementations = "deny"
unreachable_pub = "deny"
unused_qualifications = "deny"
unused_lifetimes = "deny"
trivial_casts = "deny"
trivial_numeric_casts = "deny"

[workspace.lints.clippy]
all = { level = "deny", priority = -1 }
pedantic = { level = "deny", priority = -1 }
must_use_candidate = "allow"            # reason: false positives; §4.2 states where #[must_use] goes
# restriction lints, chosen one by one
unwrap_used = "deny"
expect_used = "deny"
panic = "deny"
unreachable = "deny"                    # a proven-unreachable arm uses #[expect(.., reason = proof)]
todo = "deny"
unimplemented = "deny"
dbg_macro = "deny"
print_stdout = "deny"
print_stderr = "deny"
exit = "deny"
indexing_slicing = "deny"
arithmetic_side_effects = "deny"
as_conversions = "deny"
float_arithmetic = "deny"               # §5
lossy_float_literal = "deny"
wildcard_enum_match_arm = "deny"
shadow_unrelated = "deny"
undocumented_unsafe_blocks = "deny"
multiple_unsafe_ops_per_block = "deny"
mem_forget = "deny"
clone_on_ref_ptr = "deny"
rc_buffer = "deny"
allow_attributes_without_reason = "deny"
mod_module_files = "deny"
tests_outside_test_module = "deny"
```

`clippy.toml` holds the following:

```toml
too-many-lines-threshold = 60
allow-unwrap-in-tests = true
allow-expect-in-tests = true
allow-panic-in-tests = true
allow-indexing-slicing-in-tests = true
disallowed-types = [
  { path = "std::collections::HashMap", reason = "§5: iteration order; use BTreeMap or a sorted Vec" },
  { path = "std::collections::HashSet", reason = "§5: iteration order; use BTreeSet or a sorted Vec" },
]
disallowed-methods = [
  { path = "std::time::SystemTime::now", reason = "§5: time only through the Clock port" },
  { path = "std::time::Instant::now", reason = "§5: time only through the Clock port" },
  { path = "std::env::var", reason = "§5: configuration is passed in, not read from the environment" },
  { path = "std::env::var_os", reason = "§5: configuration is passed in, not read from the environment" },
]
```

**Suppressions in library code.** Any local `#[allow(..)]` or `#[expect(..)]` MUST carry
`reason = "..."` and be scoped to the smallest item. Prefer `#[expect]`, so a stale suppression
fails the build. A suppression needs either the brief's permission or a reviewer's agreement.

**Non-library targets.** These are the **only** lint headers allowed. `xtask` checks them word for
word.

1. **Unit-test modules.**

   ```rust
   #[cfg(test)]
   #[allow(clippy::arithmetic_side_effects, clippy::as_conversions, clippy::shadow_unrelated, reason = "test code")]
   mod tests { … }
   ```

2. **The root of each integration-test binary and each bench.**

   ```rust
   #![allow(missing_docs, clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing,
            clippy::arithmetic_side_effects, clippy::as_conversions, clippy::float_arithmetic,
            clippy::disallowed_methods, clippy::disallowed_types, clippy::tests_outside_test_module,
            reason = "test/bench target")]
   ```

3. **`xtask/src/main.rs`.**

   ```rust
   #![allow(missing_docs, clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing,
            clippy::arithmetic_side_effects, clippy::as_conversions, clippy::float_arithmetic,
            clippy::disallowed_methods, clippy::disallowed_types, clippy::tests_outside_test_module,
            clippy::print_stdout, clippy::print_stderr, clippy::exit, reason = "xtask target")]
   ```

These headers use `allow`, not `expect`, because which lints fire differs from file to file.
Verifiers compare them word for word, ignoring whitespace, because rustfmt reflows them.
`cargo xtask check-manifests` checks that every crate's `[lints]` table is exactly
`workspace = true`, so no crate can relax a workspace lint. Each crate has **one**
integration-test binary, `tests/it/main.rs`, with modules beside it, so heavy
dependencies such as wasmtime are linked only once.

### 2.2 Build profiles

Profiles live only in the root `Cargo.toml`.

| Profile | Settings |
| --- | --- |
| `dev` | Defaults, plus `[profile.dev.package."*"] opt-level = 2`. Dependencies such as Cranelift build optimized, so tests that compile Wasm stay fast. Workspace crates keep their debug assertions |
| `release` | `codegen-units = 1`, `lto = "fat"`, `opt-level = 3`, `debug = "line-tables-only"`. `overflow-checks` stays at its default, because `arithmetic_side_effects` already makes every operation explicit. Binaries add `panic = "abort"`, because a host bug is fail-stop by design |
| `bench` | Inherits `release`. Shipped binaries and gate runs always use fat LTO |

Fuzzing runs with `cargo fuzz -a`, so `debug_assert!` checks are live.

---

## 3. Repository layout

```
colossal/
├── Cargo.toml              workspace: members, [workspace.package], [workspace.dependencies], [workspace.lints], profiles
├── Cargo.lock
├── rust-toolchain.toml  rustfmt.toml  clippy.toml  deny.toml  typos.toml  .editorconfig  .gitignore
├── README.md  LICENSE  CONTRIBUTING.md  SECURITY.md  CODE_OF_CONDUCT.md  CHANGELOG.md  CLAUDE.md
├── crates/
│   └── colossal-<name>/
│       ├── Cargo.toml       inherits [workspace.package]; [package.metadata.colossal] layer = N
│       ├── README.md        purpose, layer, contract, design IDs; included as the crate docs
│       ├── src/lib.rs       crate attributes and docs, mod declarations, pub re-exports, nothing else
│       ├── src/<module>.rs  (and src/<module>/ for its children; mod.rs is banned)
│       ├── tests/it/        the one integration-test binary (main.rs + modules)
│       ├── tests/golden/    golden vectors as annotated hex text (*.hex)
│       └── benches/
├── guests/                 a separate workspace: Wasm test guests, built by xtask, target features pinned
├── fuzz/                   a separate workspace: cargo-fuzz targets and corpora, pinned nightly
├── xtask/                  repository automation, plus unsafe-allowlist.toml
├── docs/  design/  engineering/  plan/  adr/
└── .github/
```

### 3.1 Crates

- **Naming.** Every crate is named `colossal-<noun>`, and its directory has the same name.
- **One concern per crate.** A crate exists because of a boundary the design draws: a different
  layer, a different trust level, a different dependency set, or code shared by host and guest.
- **Layer number.** Every crate declares `[package.metadata.colossal] layer = N`.
- **Dependencies point downward only.** A crate MUST NOT depend on a crate of a higher layer.
  `cargo xtask check-manifests` enforces this.
- **Wasmtime stays inside.** Wasmtime types never cross the public API of `colossal-engine`. The
  engine is an adapter, and the rest of the system speaks our own types.
- **License.** The license is declared once, as `license = "Apache-2.0"` in `[workspace.package]`.
  Files carry no per-file license headers.

### 3.2 Modules and files

- **`lib.rs` is the API surface.** It holds crate attributes (such as `#![no_std]` and
  `#![doc = include_str!("../README.md")]`), `mod` declarations and `pub use` re-exports, and
  nothing else.
- **One concern per module.** A module holds one concern: a type and its impls, or one algorithm.
- **No grab-bag modules.** Modules named `utils`, `helpers`, `common`, `misc` or `types` are banned.
- **Size.** A file over 400 lines is a review flag; the coder splits it or justifies it in the report
  back. A function over 60 lines fails `too_many_lines`, and keeping one needs
  `#[expect(clippy::too_many_lines, reason = "...")]` that the reviewer agrees to.
- **Order within a file:**
  1. module docs (`//!`);
  2. `use` items;
  3. constants;
  4. each type, followed by its impls;
  5. free functions;
  6. `#[cfg(test)] mod tests`.
- **Imports** stay exactly as rustfmt formats them. Glob imports are banned except `use super::*;`
  inside `mod tests`.

---

## 4. Design rules

### 4.1 Structure: functional core, imperative shell

- **Pure core.** Decisions are pure functions over plain data. Validation, instrumentation, outcome
  mapping, quota arithmetic and encoding are all decisions. A pure function needs no mocks, and
  property tests can reach it.
- **I/O at the edges.** I/O, wasmtime, the OS, clocks and randomness sit at the edges, behind
  **ports**: small traits that state one capability, such as `SeedSource`, `KvView` or `Clock`.
- **When a port is allowed.** A port is created only when either of these holds:
  - (a) the design names an alternative implementation;
  - (b) a test needs to replace the real thing to stay deterministic or fast.

  A trait we define with one implementation and no test double MUST NOT exist.
- **Dispatch.** Hot paths use static dispatch (generics). `dyn Trait` is allowed off the hot path,
  where it simplifies.

### 4.2 Boundaries and APIs

- **Visibility.** Default to private, then `pub(crate)`. `pub` only for the crate's intended API.
- **Documentation.** Public items document their purpose, invariants and errors (`# Errors`), plus a
  doc example when use isn't obvious.
  - Library items have no `# Panics` section, because library code doesn't panic (§4.4).
  - `missing_panics_doc` flags any item that can panic.
- **`#[non_exhaustive]` is not used on workspace types** until their crate is published. Adding a
  variant must break every match, so the compiler finds every place the change touches.
- **`#[must_use]`** goes on outcome, rejection, guard and typestate types. It goes on functions only
  where ignoring the return value is a bug.
- **No leaked dependency types.** Public signatures MUST NOT expose types from external crates
  unless that is the purpose of the crate.
- **No stringly-typed APIs.** Use enums for closed sets and newtypes for identifiers.
- **No `bool` parameters** on `pub` or `pub(crate)` functions. Use a two-variant enum that names
  both cases.
- **Builders** only when a constructor would take four or more optional settings.

### 4.3 Types encode the rules

- **Newtypes** for every domain quantity and identifier: `Gas`, `StepSeq`, `PageCount`,
  `ProfileId`, `AgentId`. A bare integer MUST NOT cross a module boundary when it means something.
  Domain newtypes expose `checked_*` and `saturating_*` methods, and never implement `Add` or `Sub`.
- **Guest offsets.** Guest offsets and lengths are the `colossal-abi` newtypes `GuestPtr` and
  `GuestLen`.
  - Their `to_usize()` holds the **only** `as` conversion in the workspace, under
    `#[expect(clippy::as_conversions, reason = "...")]`.
  - It is backed by `const _: () = assert!(usize::BITS >= 32);`.
  - Every other conversion uses `From` or `TryFrom`.
- **Illegal states don't compile.** Use enums instead of flag combinations, and typestate for
  lifecycles where a misuse would be a bug. For example, an instance that has not been reset cannot
  start a step.
- **Validated constructors.** Configuration is plain data with constructors that check it
  (`Limits::new(..) -> Result<Limits, LimitsError>`). Every default cites the design ID that
  justifies its value.
- **Explicit encodings.** Any value that is persisted, hashed or sent across the ABI has an explicit
  encoding: little-endian, versioned, with a golden test (§6.4).

### 4.4 Errors versus outcomes

The design separates three things, and the type system MUST keep them apart:

1. **Rejections and outcomes** are caused by the guest. They are deterministic, part of the
   contract, and recorded. Examples: `Rejection::SharedMemory` and `Outcome::Aborted(Gas)`. These
   are **values**, not errors.
2. **Host faults** are infrastructure failures, never recorded as outcomes (L1-D4). They have a
   dedicated type that callers must handle separately.
3. **Programming errors** are violated internal invariants. They are checked with `debug_assert!`
   and are made structurally impossible in release builds. They are never "handled" at run time.

Error types follow these rules:

- **Exact variants.** Each fallible operation's error type has exactly the variants that operation
  can produce. There is no catch-all variant, and no `Box<dyn Error>`, `anyhow` or `eyre` in library
  crates.
- **Implementation.** Use `thiserror`. The exception is `colossal-abi`, which has zero dependencies
  and implements `core::error::Error` by hand.
- **`Display` text** is lowercase, has no trailing period, and doesn't repeat the text of
  `source()`.
- **Library code never panics on any input.** A branch that is proven unreachable uses
  `#[expect(clippy::unreachable, reason = "<the proof>")]`.

### 4.5 Patterns we use

| Pattern | Use it for |
| --- | --- |
| Ports and adapters | Every boundary to wasmtime, the OS, time, entropy and storage |
| Newtype | Every domain quantity and identifier |
| Typestate | Lifecycles where a call in the wrong state is a bug |
| Pure pipeline | Multi-stage transforms such as validate → instrument → compile. Each stage maps one typed artifact to the next |
| Strategy, as a generic parameter | A policy the design says will vary |
| Visitor over the parser's events | Analyzing Wasm without building an AST we don't need. Classify every operator with `wasmparser::for_each_operator!`. The `_` arm that wasmparser's non-exhaustive enum forces must return a rejection |
| RAII guards | Resources that must be released or reset on every path, such as a slot |

### 4.6 Anti-patterns that fail review

- **God objects**, and structs that collect unrelated responsibilities.
- **Global state:**
  - `static mut`;
  - lazy statics for configuration;
  - singletons;
  - thread-locals that carry logic state.

  Dependencies are passed in.
- **Ownership tangles:**
  - `Rc<RefCell<_>>` webs;
  - `Arc<Mutex<_>>` on any hot path;
  - shared mutable state across threads in L1, except the broker↔compute ring that its ADR defines,
    and wasmtime's own `Engine` sharing.
- **Abstraction for its own sake:**
  - generic towers;
  - trait hierarchies that imitate inheritance;
  - `Deref` used for inheritance;
  - macros used for logic (macros are only for removing declarative repetition).
- **Speculative work:**
  - configuration knobs, feature flags or extension points that the design doesn't call for;
  - backward-compatibility shims before 1.0.
- **Clone and collect to satisfy the borrow checker** on hot paths.
- **Ad-hoc encodings:** `format!`/`to_string` used for anything other than human-readable
  diagnostics.
- **Scattered platform code:** `#[cfg(target_os = ...)]` spread through logic. Platform code lives
  in one `sys` module per crate, behind a portable interface.
- **Comments that narrate what the code does.** Comments explain why and cite design IDs.
- **Commented-out code.** It is never allowed.
- **Untracked TODOs.** `TODO` is allowed only as `// TODO(#issue): ...`.

### 4.7 Small policies

| Area | Policy |
| --- | --- |
| `#[inline]` and `#[cold]` | Only with a benchmark that shows the effect |
| Logging | No `log` or `tracing` dependency in L1. Observability is L7 |
| `build.rs` | Requires an ADR |
| Cargo features | Additive only. Every combination is checked with `cargo hack --feature-powerset`. No feature exists without a design reason |
| Contributions | Inbound = outbound under Apache-2.0, with no CLA or DCO. `CONTRIBUTING.md` states that the code is developed with AI assistance under these standards |
| Publishing | `cargo-semver-checks` and docs.rs metadata become required at the first crates.io release |

---

## 5. Determinism

This section applies to any code that can influence a step's outcome, persisted or hashed bytes, or
a profile id. Treat it as all of L1 unless proven otherwise.

- **Unordered collections.** No iteration over hash-ordered collections; `clippy.toml` bans them.
  Use `BTreeMap`, sorted `Vec`s or index maps.
- **Time, entropy and environment** are read only through injected ports (`Clock`, `SeedSource`).
  The direct calls are banned in `clippy.toml`.
- **Floating point.** No floating point in host decisions (`float_arithmetic`).
- **Threads.** No dependence on thread scheduling, address values, allocation order or `TypeId`
  ordering.
- **Encodings.** Every encoding is explicit (little-endian, fixed widths) and versioned.
- **Profile version.** Any change that can alter what a guest observes MUST bump the version
  constant that feeds `profile_id` (L1-D4). This covers the instrumentation, the gas table, the
  engine configuration, limits and pinned crate versions. A golden test pins the profile hash, so an
  accidental change fails CI.
- **Guest-observable values** come only from `ctx` or the journal, never from host state that isn't
  recorded.
- **Guest fixtures.** Pin their Wasm target features in `guests/.cargo/config.toml`, because a
  toolchain bump changes rustc's defaults and therefore the fixture bytes.

---

## 6. Testing

### 6.1 What every change needs

| Change | Required tests |
| --- | --- |
| New behaviour | Unit tests for each rule and edge case, named for the behaviour (`rejects_shared_memory`) |
| Parser or decoder of untrusted bytes | Property tests (`proptest`) and a fuzz target in `fuzz/`. A malformed input never panics, hangs or allocates without bound |
| Encoder plus decoder | A round-trip property test, and golden vectors derived by hand from the ADR |
| Transform of Wasm | A differential test: the instrumented and original module agree on every input in the corpus, apart from the metering |
| Anything on the step path | A benchmark that covers the changed code (§8.2) |
| Bug fix | A regression test that fails before the fix |

### 6.2 Test hygiene

- **Deterministic.** Tests are seeded, with no network, no sleeps and no dependence on wall-clock
  time. `proptest-regressions/` is committed.
- **Fast.** A crate's unit suite runs in under 10 s. Anything slower is marked and runs in a
  separate CI job.
- **Black-box integration tests.** Integration tests in `tests/it/` use only the public API.
  White-box tests live next to the code.
- **Readable fixtures.** Fixtures are built by `xtask` from source in `guests/`, or written as WAT
  inline.
- **Text over binaries.**
  - Golden vectors are annotated hex text: `tests/golden/*.hex`.
  - `fuzz/corpus/` may hold binary inputs.
  - Any other checked-in binary blob needs an ADR.

### 6.3 Coverage and mutation

- **Coverage** is reported in CI. There is no percentage target.
- **Mutation testing.** `cargo mutants --in-diff` runs on every task's changed library code
  (workflow §5). A surviving mutant is a finding.

### 6.4 Golden tests

Any persisted or hashed format has a golden test that pins its exact bytes. Updating a golden file
is a deliberate act in its own commit, with the maintainer's approval (workflow §1.1), and the
commit explains why the format changed.

---

## 7. Safety and security

### 7.1 Untrusted input

- **Hostile by default.** All guest-provided data (module bytes, memory, ABI arguments, output
  records) is hostile.
- **Bounds and limits.** Every length, index and count is bounds-checked before use, and capped
  before it drives an allocation.
- **Input never causes a panic.** No input may cause a panic, an unbounded loop or unbounded memory
  use.
- **Validate at the entry.** Validation happens once, at the boundary. Inner code takes
  already-validated types; parse, don't validate.

### 7.2 `unsafe`

- **Denied by default.** `unsafe_code` is denied workspace-wide.
- **The allowlist.** An `allow(unsafe_code)` or `expect(unsafe_code)` attribute is permitted only
  on modules listed in `xtask/unsafe-allowlist.toml`. Each entry carries a one-line justification
  and the ADR that admitted it. `cargo xtask check-unsafe` checks those attributes, and rustc rejects
  every other `unsafe`.
- **Every block** is minimal, holds one unsafe operation, and has a `// SAFETY:` comment proving its
  preconditions.
- **Preconditions come from types or from checks.** A precondition comes from a type, or from a
  check that always runs and returns a host fault. **A `debug_assert!` never discharges a `SAFETY:`
  precondition.**
- **Safe API.** Every `unsafe fn` has `# Safety` docs. Unsafe code exposes a safe API whose
  invariants are tested.
- **Miri and loom.** The unsafe core works on plain memory so Miri can test it. Miri can't execute
  Cranelift output, seccomp or Landlock. The ring's concurrency is model-checked with `loom`.
- **Review.** Two unsafe verifiers review every change to allowlisted code, and the maintainer
  approves it (workflow §1.1).
- **Known entries.** Wasmtime's `Module::deserialize_file` is `unsafe`. Its allowlist entry is
  defined by the template ADR (M3-DT3).

### 7.3 Secrets and network

L1 code holds no secrets and opens no sockets (L1-D7).

---

## 8. Performance

### 8.1 The hot path

The **hot path** is per-step code:

- dispatching a step;
- the host functions (`rt.*`);
- metering checks;
- outcome mapping;
- output record handling.

On the hot path:

- **No heap allocation in steady state.** Reuse buffers owned by the slot or the core.
- **No locks, atomics or syscalls**, except those the design budgets.
- **No dynamic dispatch** without a benchmark that shows it costs nothing measurable.
- **No formatting or logging.**
- **No copies of guest payloads** beyond the one copy the ABI defines.

### 8.2 Benchmarks

- **What gates a PR.** PRs are gated on instruction counts from `gungraun` (formerly
  `iai-callgrind`), run in Linux CI. A regression over **2%** blocks the merge unless an ADR accepts
  it.
- **Wall clock.** Criterion wall-clock numbers are only indicative, except in gate runs on the
  reference machines.
- **Coverage of changes.** A hot-path PR needs a benchmark, new or existing, that covers the changed
  code.
- **Naming.** Gate benchmarks are named after their gate (`g1_1_instantiate`).
- **Budgets come from the design.** They are the physics tables, and the code cites the budget it
  serves.

### 8.3 Dependencies

**A new dependency** needs the maintainer's approval (workflow §1.1), plus a written justification:

- what it does, and why std or existing code isn't enough;
- the number of transitive crates it brings in;
- its compile-time and binary-size impact;
- its maintenance status;
- its license and its `unsafe` surface.

**How dependencies are declared:**

- They are declared once, in `[workspace.dependencies]`, with `default-features = false`, and only
  the features actually needed are enabled.
- No duplicate major versions without a `deny.toml` exception that carries a reason.

**The wasmtime family.** `wasmtime`, `cranelift-*`, `wasmparser` and `wasm-encoder` are pinned
exactly (`=x.y.z`).

- We track wasmtime's **LTS** line: every 12th release, with 24 months of security fixes, and an
  MSRV that doesn't rise within the line.
- Bumping it is its own PR, and it updates the profile golden.

**Already approved:**

| Where | Crates |
| --- | --- |
| L1 runtime | `wasmtime`, `wasmparser`, `wasm-encoder`, `thiserror` (not in `colossal-abi`) |
| Dev only | `proptest`, `criterion`, `gungraun`, `wat` |
| `fuzz/` only | `libfuzzer-sys`, `arbitrary`, `wasm-smith` |
| `xtask` only | `toml` |

Procedural-macro-heavy crates (serde and the like) are not allowed in L1 runtime crates.

---

## 9. Documentation

- **Crate README.** Every crate's `README.md` is its crate docs. It states the crate's purpose, its
  layer, the design IDs it implements, and its main invariants.
- **Module docs.** Every module starts with `//!` docs: its one responsibility, and the design IDs
  it implements.
- **Item docs.** Public items are documented (§4.2) and use intra-doc links. Doc examples compile
  and run; `ignore` needs a reason.
- **Design changes go through an ADR.** If code reveals that the design is wrong or incomplete, the
  author stops and reports it, and the lead raises an ADR. Code never silently diverges from the
  design.
- **Changelog.** `CHANGELOG.md` is generated by `git cliff` when a milestone closes. It is never
  edited by hand in task PRs.
- **Prose style.** Short sentences, plain words, exact numbers with units.

---

## 10. Enforcement

| Rule | Enforced by |
| --- | --- |
| Formatting | `cargo fmt --check` |
| Lints (§2.1) | `cargo clippy --workspace --all-targets --locked -- -D warnings`; `cargo xtask check-manifests` (no crate relaxes the workspace lint table); lint headers by the verifiers |
| Layer direction (§3.1) | `cargo xtask check-manifests` |
| `unsafe` allowlist (§7.2) | `cargo xtask check-unsafe` |
| Task scope | The verifiers compare `git diff --name-only` with the brief's Scope (workflow §3.2) |
| Supply chain (§8.3) | `cargo deny check` on every PR. Advisories are also checked daily, so a new upstream advisory surfaces on its own and not in someone's PR |
| Unused dependencies | `cargo machete` |
| Spelling | `typos` |
| Docs build | `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked` |
| Tests (§6) | `cargo nextest run --workspace --locked` and `cargo test --workspace --doc --locked` |
| Public API | `cargo public-api` snapshot diff |
| Fuzz targets | Every PR builds each target and replays its corpus. Scheduled runs fuzz each target for 10 min, with `-rss_limit_mb=2048 -timeout=10` |
| Determinism across architectures | An arm64 job runs alongside x86-64, on GitHub arm64 runners once the repository is public, and on the reference arm64 machine until then |
| Everything else | The verifier checklists in [workflow.md](workflow.md) |

`cargo xtask ci` runs every automated per-PR check locally, in CI order. Nobody reports or opens a PR
without it passing.
