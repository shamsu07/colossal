# Layer 1 plan: Execution

Layer 1 runs untrusted agent code safely and deterministically. It owns:

- the Wasm sandbox;
- stackless steps;
- the five-function host ABI;
- the determinism contract;
- budgets;
- templates and instances;
- the process model.

The source of truth is [architecture.md § L1](../design/architecture.md). This plan only orders the
work. Task briefs live in [briefs/](briefs/), one file per task, written just in time.

Status: **not started.** Milestones run in order. Tasks within a milestone run in parallel only
when their scopes are disjoint (workflow §3.2).

## Scope

**In scope:** the design's L1 contract, L1-D1 to L1-D7, and the gates for the **default
(explicit-state) profile**.

**Not in this plan:**

- **The image profile** (card marking and G1.2). It is an opt-in extension, planned once the default
  profile is validated.
- **The guest-side WASI shim and the patched CPython platform image.** These are SDK work. Gates that
  need CPython use a stock CPython WASI build, pinned by SHA-256 (ADR required), as a measurement
  guest.
- **Layers 2–7.** Where L1 needs something from above, such as the kv view or seeds, it defines a
  *port*, and tests supply a double.

Two L1 gates can't be measured inside this scope:

- **G1.2**, because it belongs to the image profile;
- **the sealed-template part of G1.4**, because it needs the patched CPython.

ADR-0006 will record both. The default profile is then tagged `layer1-default-validated`.

## Crates

| Crate | Layer | Responsibility | Depends on |
| --- | --- | --- | --- |
| `colossal-abi` | 1 | The ABI contract shared by host and guests: import and export names, status codes, input and output record framing, ABI error codes. `no_std`, zero dependencies | — |
| `colossal-module` | 1 | Module admission. Validates the feature policy and structural limits, then instruments (gas, stack, table mirror) and emits. The passes are versioned | `wasmparser`, `wasm-encoder`, `thiserror` |
| `colossal-engine` | 1 | Executes steps: deterministic wasmtime configuration, profile ids, templates, instance slots, host functions, budgets mapped to outcomes, host faults | `colossal-abi`, `colossal-module`, `wasmtime`, `thiserror` |
| `colossal-sandbox` | 1 | Process isolation: compute processes, seccomp and Landlock (Linux), the broker↔compute ring | `colossal-abi`, `colossal-engine` |

Design teams may split or merge crates, but only through an ADR the maintainer accepts.

## Milestones

Legend:

- **DT**: a design team runs first. Its output is a proposed ADR the maintainer must accept.
- **T**: a coder task. Tasks after a DT get their tests from a test author first.
- **S**: a spike on a `spike/*` branch that never merges; its results go into an ADR.

Every T ships its own tests (workflow §3).

### M0: Foundation (repository and tooling, no runtime code)

In merge order. CI (T3) lands early so that branch protection can require it.

| ID | Task |
| --- | --- |
| M0-L | **Initial commit (lead, done):** design, engineering docs, role prompts, plan, `CLAUDE.md`, README, LICENSE, `.gitignore` |
| M0-T1 | Workspace manifest, `rust-toolchain.toml`, `rustfmt.toml`, `clippy.toml`, `.editorconfig`, `.gitignore`, the `[workspace.lints]` table and profiles, exactly as standards §2 specifies |
| M0-T2 | `xtask` crate: `cargo xtask ci`, running the CI steps in order |
| M0-T3 | GitHub Actions `ci.yml`: ubuntu, `xtask ci`, rust-cache, concurrency, skip drafts, actions pinned by SHA, least-privilege permissions. *After this merges, the lead turns on branch protection* |
| M0-T4 | `xtask check-layers`, `check-unsafe` (looks for `allow` and `expect` attributes on `unsafe_code`), `check-scope` and `check-headers` (the §2.1 lint headers, word for word), wired into `ci` |
| M0-T5 | `deny.toml`, `typos.toml` and `cargo machete`, wired into `ci`. A daily workflow checks advisories |
| M0-T6 | CI lint of PR titles and AI attribution; `cargo public-api` snapshot tooling; coverage report |
| M0-T7 | `fuzz/` workspace with its pinned dated nightly; `xtask fuzz <target> <duration>`; corpus replay on every PR, plus a scheduled fuzz workflow |
| M0-T8 | `guests/` workspace with its target features pinned; `xtask build-guests`; one minimal guest that builds to wasm32 |
| M0-T9 | Community files: `CONTRIBUTING.md`, `SECURITY.md`, `CODE_OF_CONDUCT.md` (Contributor Covenant 2.1), PR and issue templates |

**Exit:** `cargo xtask ci` passes locally and in CI, `main` is protected, and the fuzz and guest
pipelines each build one target.

### M1: ABI contract (`colossal-abi`)

| ID | Task |
| --- | --- |
| M1-DT | **ABI v1.** The five imports and three exports with exact signatures; status codes; input framing (Event, Resume, Continue, Aborted); output record kinds (KvPut, KvDel, Send, Effect, SetTimer, Reply, Log, Done) and their framing; error codes; versioning; size limits; hand-derived golden byte vectors. Produces **ADR-0002** |
| M1-T1 | Crate skeleton, name constants, status codes |
| M1-T2 | Input framing: encode and decode, with round-trip properties, goldens and a decoder fuzz target |
| M1-T3 | Output record framing: encode, and a zero-copy, bounded decode, with round-trip properties, goldens and a decoder fuzz target |

**Exit:** ADR-0002 is accepted, the goldens pin the encodings, and each decoder is fuzzed for 1 h
with no findings.

### M2: Module admission (`colossal-module`)

| ID | Task |
| --- | --- |
| M2-DT1 | **Policy, limits and counters.** The pipeline's typed artifacts. The feature policy and structural limits (L1-D1). The counter globals and how the host reads and sets them. One combined check for slicing and gas. How pass versions feed the profile. Produces **ADR-0003** |
| M2-DT2 | **Gas and stack metering.** The gas cost model per basic block and per byte of bulk operations. Stack metering across exception handling and tail calls (L1-D4). Produces **ADR-0004** |
| M2-DT3 | **Table mirror.** The rewrite that makes the mirror authoritative, plus index validation (L1-D6). Produces **ADR-0005** |
| M2-T1 | Differential harness, run first on an identity pipeline: an admitted module must agree with the original on the guest corpus |
| M2-T2 | Feature-policy validator |
| M2-T3 | Structural-limits validator |
| M2-T4 | Gas metering pass |
| M2-T5 | Stack metering pass |
| M2-T6 | Table-mirror rewrite |
| M2-T7 | Pipeline assembly, pass versioning, golden version constants |
| M2-S | **Spike, early G1.5 and G1.4:** a stock CPython WASI build plus pyperformance on plain wasmtime, metered vs. unmetered, plus peak private pages. Results go into an ADR. This runs early because Appendix A ranks these as the top risks |

Each validator and pass ships with fuzz targets: the code never panics, and its output always
validates.

**Exit:** the differential harness is green on the full pipeline; every target has been fuzzed for
1 h with no findings; coverage of store and call opcodes is verified; the M2-S results are recorded.

### M3: Engine (`colossal-engine`)

| ID | Task |
| --- | --- |
| M3-DT1 | **Configuration and profile.** The deterministic wasmtime configuration and the `profile_id` hash. Produces **ADR-0007** |
| M3-DT2 | **Step API and host functions.** The step API and its typestate lifecycle; the ports (`SeedSource`, `KvView`, `Clock`); binding the five host functions to `ctx`; mapping traps to outcomes versus host faults. Produces **ADR-0008** |
| M3-DT3 | **Templates and slots.** Template build with Wizer, `.cwasm` compilation in a separate process, pooling slots and template affinity, and the `unsafe` allowlist entry for `Module::deserialize_file`. Produces **ADR-0009** |
| M3-T… | Written from ADRs 0007–0009. Each task ships end-to-end tests that use guests from `guests/` |

**Exit:** every rule in the L1 contract has an end-to-end test.

### M4: Gates, part 1

| ID | Task |
| --- | --- |
| M4-DT | **Gate methodology**, fixed before any numbers exist: the workloads, environments, statistics and pass rules for G1.1, G1.3, G1.4, G1.5, G1.6, G1.7 and G1.9. Produces **ADR-0010** |
| M4-T… | One harness per gate, under `benches/` or `xtask` |

**Exit:** every gate has a reproducible harness and recorded results. A failure triggers the
workflow §8 response.

### M5: Isolation (`colossal-sandbox`)

| ID | Task |
| --- | --- |
| M5-DT | **Process model.** Spawning compute processes; the seccomp profile; Landlock; the broker↔compute SPSC ring and its protocol; IBPB and core scheduling; the macOS development fallback; the `unsafe` allowlist entries. Produces **ADR-0011**; it may split into several ADRs |
| M5-T… | Written from those ADRs |
| G1.8 | Escape drill |

### M6: Validation

1. Run every L1 gate on the reference machines and record the results.
2. Write ADR-0006, which covers the gates outside this scope.
3. Write the ADR "Layer 1 (default profile) validated".
4. Tag `layer1-default-validated`.
5. Only then does Layer 2 planning start.

## Environments

| Environment | Used for |
| --- | --- |
| macOS arm64 (the maintainer's machine) | Development. Everything except the Linux-only parts builds and tests here |
| A local Linux VM | Linux-only tests before their PRs |
| CI on Ubuntu x86-64 | Every PR |
| Reference bare metal: x86-64 Linux, plus an arm64 Linux machine for G1.3 | The final gate numbers. **Not yet provided** |

## Open questions for the maintainer

1. **Reference hardware.** Which x86-64 and arm64 bare-metal machines are the gate reference? This
   must be settled before M4.
2. **Branch protection.** On a private repository it needs GitHub Pro. Until then, the workflow
   rules are enforced by process.
