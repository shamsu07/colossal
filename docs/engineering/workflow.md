# Workflow

This document covers how work moves from an idea to a merged commit: who decides what, how tasks
are written, how code is verified, and how git and GitHub are used. Code itself is governed by
[standards.md](standards.md).

The project is built **bottom-up, one layer at a time**. A layer is *validated* only when every
falsification gate the design defines for it passes. Work on the next layer does not start until
then.

**Normative sources.** Only [architecture.md](../design/architecture.md) and *accepted* ADRs are
normative for the design. `v1-draft.md`, `v1-critique.md` and `stress-tests.md` are history: they
explain why, but they do not bind.

---

## 1. Roles

Most code here is written by AI agents under a lead. Each role is deliberately narrow, so no one
both writes and approves the same code. Role prompts live in
[agents/](agents/), and every agent receives its role prompt together with its brief.

| Role | Does | Never does |
| --- | --- | --- |
| **Maintainer** (shamsu07) | Owns the repository and the design. Holds the decision rights in §1.1 | — |
| **Lead** (the main session, acting for the maintainer) | Plans; splits work into tasks; writes briefs; dispatches agents; reads every diff; decides disputes within accepted ADRs; runs git and GitHub operations | Writes production code or tests; merges anything §1.1 reserves to the maintainer |
| **Design team** (2–3 agents per complex chunk) | Proposes, attacks and revises a design. The output is a *proposed* ADR with exact interfaces, crate versions pinned, and APIs checked against those versions | Writes production code |
| **Test author** (one agent per task that needs one, §2 step 4) | Writes black-box tests from the brief and the ADR alone, before the code exists | Sees or writes the implementation |
| **Coder** (one agent per task) | Implements one brief on its own branch and worktree, until the tests pass and `cargo xtask ci` is clean | Edits tests it didn't write; changes anything outside the brief's Scope; merges |
| **Verifier** (fresh agents that never saw the code being written) | Reviews one verified SHA against the brief, the standards and the design, and reports findings | Fixes the code it reviews |

### 1.1 Decision rights

| Decision | Who decides |
| --- | --- |
| Accepting an ADR, any change to the design, any exception to the standards | Maintainer (by merging the ADR PR) |
| A new dependency, an `unsafe` allowlist entry, any change to allowlisted `unsafe` code, a crate split or merge | Maintainer |
| Changing a golden format, a gate threshold or a gate's methodology | Maintainer |
| Waiving a Blocker or Major finding | Maintainer |
| What to do after a gate fails, and declaring a layer validated | Maintainer |
| How work is split, ordered and briefed, within accepted ADRs | Lead |
| Refining an interface without changing semantics, wire format or ABI (recorded in the PR) | Lead |
| Waiving a Minor finding (with the reason written in the PR) | Lead |
| A dispute between a coder and a verifier | Lead; anything about what the design means goes to the maintainer |

**What the lead never merges.** The lead never merges a PR that touches any of these; the
maintainer does:

- `docs/adr/`, `docs/design/` or `docs/engineering/`;
- `CLAUDE.md`;
- `xtask/unsafe-allowlist.toml`.

**What can be cited.** No brief cites a *proposed* ADR.

---

## 2. Life of a change

```
plan ─► [design team ─► proposed ADR PR ─► maintainer merges]
      ─► brief (committed first on the task branch)
      ─► [test author writes tests]        (mandatory after a design team)
      ─► coder ─► local gate ─► commit (round N)
      ─► verifiers on that SHA (correctness · standards · performance · unsafe)
           │ findings ─► coder fixes ─► new SHA ─► re-verify   (max 2 fix rounds)
           ▼ clean
      ─► lead reads the diff ─► PR (reports as comments) ─► CI green ─► squash-merge
```

1. **Plan.** The layer plan (`docs/plan/layer-N.md`) lists milestones and tasks.
2. **Design first, when it's complex.** A chunk is *complex* if any of these holds:
   - it introduces a public interface other crates will rely on;
   - it touches `unsafe`;
   - it changes what a guest observes;
   - its correctness is not obvious (instrumentation, encodings, protocols).

   For a complex chunk, a design team runs first:
   1. One agent proposes.
   2. One or two agents attack the proposal.
   3. The proposer revises.
   4. The lead opens the result as a **proposed ADR PR**, which the maintainer accepts by merging.

   ADRs pin crate versions. They check every wasmtime, wasmparser and Wizer API they rely on,
   against that version's docs or a compiled spike.
3. **Brief.** The lead writes the brief from the template (§4) at
   `docs/plan/briefs/<task-id>.md`, and commits it first on the task branch. Any later change to the
   brief is a lead commit that states why. The squashed commit therefore carries the brief and the
   code together.
4. **Tests first.** This step is mandatory for tasks under a design team; otherwise the lead
   decides.
   - A test-author agent gets the brief, the ADR and the design refs, and nothing else. It writes
     black-box tests against the brief's Interfaces, at least one per Behaviour rule, and commits
     them before the coder starts.
   - **Golden bytes are derived by hand from the ADR, never captured from encoder output.**
   - The coder MUST NOT edit these tests. A test the coder believes is wrong is reported, and the
     lead decides.
5. **Code.** The coder implements the brief in its worktree until the tests pass and
   `cargo xtask ci` is clean. It then commits; each fix round ends in a new commit.
6. **Verify** under the verified-SHA rule (§5).
7. **Merge.** The lead reads the whole diff and opens the PR. It posts each verifier report as a PR
   comment headed with the verified SHA. Once CI is green, it squash-merges (§6.4).

---

## 3. Tasks

A task:

- has **one concern**: one module, one rule, or one pass;
- adds about **250 changed lines or fewer, not counting tests**. Tests aren't capped;
- names **exactly** the files it may create or change;
- ships its tests with its code. Tests never come in a later task;
- leaves `main` green when it merges.

### 3.1 Lead-owned files

Briefs never list these, and only the lead changes them, in dedicated lead PRs:

- the workspace `Cargo.toml` and `Cargo.lock`;
- `deny.toml`;
- `CHANGELOG.md`;
- everything under `docs/plan/` except briefs;
- the ADR index.

**New dependencies and crates.** A dependency or crate a task needs lands first, in a lead
`build(deps)` PR, after the maintainer approves it (§1.1).

### 3.2 Parallel work

- **Disjoint scopes only.** Tasks run in parallel only if their Scope file sets are disjoint. A
  crate's `lib.rs` and `Cargo.toml` count as files in its scope.
- **At most three coders at once.**
- **Worktrees.** The lead creates each worktree outside the repository, at
  `../colossal-wt/<task-id>`, on the task's named branch.
- **Conflicts.** A rebase conflict in a Scope file goes back to the coder and triggers
  re-verification.
- **Scope check.** The verifiers compare `git diff --name-only` with the brief's Scope.

---

## 4. Brief template

```markdown
## Task <task-id>: <imperative title>         (task-id = L<layer>-M<milestone>-T<n>, e.g. L1-M2-T3)

**Crate / module:** crates/colossal-<x>/src/<module>.rs
**Branch:** <type>/<task-id>-<short-desc>      (e.g. feat/l1-m2-t3-gas-metering)
**Design refs:** architecture.md L1-D4; ADR-0003 §2; standards §4.4

### Goal
One sentence: what exists after this task that did not exist before.

### Budget
≤ N production lines (tests not counted). Going over is a Blocker (standards §1, Simplicity first).

### Read first
Existing code, sibling modules and ADR sections, by path.

### In flight
Parallel tasks and the files they own (do not touch).

### Context
The 3–6 facts the coder needs, including decisions already taken and why.

### Scope
- Create: …
- Modify: …
- Do not build: … (the tempting extras, named, so nobody builds them)

### Interfaces
Exact signatures and types, as accepted in the ADR (or "none public").

### Behaviour
Numbered rules, including every edge case, rejection and outcome. Each rule maps to ≥ 1 test.

### Constraints
Performance budget · determinism notes · unsafe (allowed or not) · dependencies (from the workspace only).

### Tests
Named tests by rule number; property, fuzz, golden and bench requirements; who writes them (test author or coder).

### Acceptance
- [ ] Every Behaviour rule has a passing test
- [ ] `cargo xtask ci` passes
- [ ] Docs per standards §9
- [ ] Within the budget, and only Scope files changed

### Report back
What was built, files changed, test names, the commit SHA, open questions, and any place the brief
seemed wrong. Never deviate silently.
```

---

## 5. Verification

### 5.1 The verified-SHA rule

- **Inputs.** Verifiers review **one commit SHA**, in a detached checkout, with read-only tools.
  They receive the brief, the design refs and the diff, but **not** the coder's summary.
- **Clean reports.** A clean report includes a traceability table: Behaviour rule → `file:line` →
  test → mutant killed.
- **Merge.** A PR merges only if its head SHA is a verified SHA.
- **Re-checks.**
  - A re-check covers the earlier findings plus the whole diff of that fix round.
  - A fix round over about 100 lines, or one that touches files outside the findings, gets a fresh,
    full verification.
- **Every finding ends in one of three states:**
  - fixed, at a SHA;
  - waived, by whom and why, following §1.1;
  - disputed and then decided, by whom.

### 5.2 Disputes and loops

- **Disputes.** The coder rebuts with evidence, and the lead decides. A question about what the
  design means goes to the maintainer.
- **Loop cap.** After two fix rounds that still leave a Blocker or Major open, the lead stops. Then
  the lead either rewrites the brief and restarts from `main` with a fresh coder, splits the task,
  or raises an ADR.
- **Calibration.** Once per milestone, the lead plants a known bug in a copy of a verified branch
  and runs verification on it. If the bug is missed, the checklist is tightened.

### 5.3 Findings that add code

A finding that asks for **more** code (a new rule, check, type or branch) must name a concrete,
realistic failure, given the code's actual inputs. For repository tooling, those inputs are our own
reviewed files. Anything else is hypothetical hardening: it is recorded as a note, not a finding.

The lead accepts an additive finding only when its failure is realistic. Findings that delete or
simplify code are always welcome.

### 5.4 Severity

| Severity | Meaning |
| --- | --- |
| **Blocker** | Wrong behaviour; broken determinism or security; a broken standards MUST; a brief rule not met; a divergence from the design |
| **Major** | A maintainability, performance or changeability problem that will cost us later; a surviving mutant that isn't shown to be equivalent |
| **Minor** | Naming, docs, or a small simplification |

Each finding states its location (`file:line`), the rule it breaks (a brief rule, a standards
section or a design ID), and why it matters.

### 5.5 Checklists

**Correctness verifier**

- [ ] Every Behaviour rule is implemented and appears in the traceability table.
- [ ] `cargo mutants --in-diff` runs on the task diff. Every surviving mutant is a Major finding,
      unless the verifier shows it is equivalent.
- [ ] Edge cases are covered: empty, maximum, off-by-one, overflow, malformed and adversarial
      inputs.
- [ ] Guest-caused conditions are values, and host failures are host faults. Nothing panics
      (standards §4.4).
- [ ] Determinism holds, and profile versions were bumped where needed (standards §5).
- [ ] The design contract is honoured exactly.
- [ ] Each of the following is a **Blocker** unless the brief allows it:
  - an existing test or golden file edited or deleted;
  - a new `#[ignore]`;
  - fewer proptest cases;
  - a new `#[allow]` or `#[expect]`.

**Standards and cleanliness verifier**

- [ ] The first question: what can be deleted or simplified (standards §1, Simplicity first)?
- [ ] The diff is within the brief's budget.
- [ ] The line test (standards §1): every line has a reason.
- [ ] Layout, file size, ordering and visibility follow §3. There are no grab-bag modules.
- [ ] Patterns are used where they fit, and no §4.6 anti-pattern appears.
- [ ] Types encode the rules (§4.3). The public API is minimal and documented, and it leaks no
      dependency types (§4.2). The `cargo public-api` snapshot diff is intended.
- [ ] Names follow the Rust API Guidelines. Comments explain why and cite design IDs.
- [ ] The code would be easy to change if the cited design decision changed.

**Performance verifier** (hot-path tasks)

- [ ] No allocation, lock, syscall, dynamic dispatch or logging per step without justification
      (§8.1).
- [ ] The benchmark exists, measures the right thing, and reports before-and-after numbers.
- [ ] The change is within the design's physics budget.

**Unsafe verifier** (any change to allowlisted code; two are required)

- [ ] Every block is minimal, holds one operation, and has a `// SAFETY:` proof that holds.
- [ ] The safe wrapper's invariants are tested, including adversarial callers.
- [ ] Miri passes on the plain-memory core, and `loom` model-checks any concurrency (standards
      §7.2).
- [ ] No `debug_assert!` discharges a `SAFETY:` precondition.

---

## 6. Git and GitHub

### 6.1 Identity

- **Authors.** Every commit on `main` is authored by the maintainer (shamsu07). GitHub records
  itself as the committer of squash merges, which is normal.
- **No AI attribution.** Commits and PRs carry no `Co-authored-by`, "Generated with" or other AI
  attribution lines. Agents MUST NOT change git config.
- **Checked in CI.** CI fails on a PR whose title, body or branch commits carry such lines. On a PR
  the lead opens, it also fails on a commit with a non-maintainer author. Outside contributors keep
  their own authorship.

### 6.2 Repository and branches

- **The repository root** is the `colossal/` directory, which has its own `.git`. Before any git
  command, an agent checks that `git rev-parse --show-toplevel` prints the colossal root.
- **`main`.**
  - It is always green.
  - The only direct push is the initial commit; everything after arrives by PR.
  - Once CI has run once, protection is turned on: PR required, the CI check required, linear
    history, no force-pushes, no bypass. Required approvals stay off, because a single account
    can't approve its own PRs.
  - Repository settings: squash merge only, squash message = PR title, head branches deleted
    automatically.
- **Task branches** are named `<type>/<task-id>-<short-desc>` and live for one task.
- **Spike branches** are named `spike/<topic>`. They answer a question, such as an early gate
  measurement, and **never merge**. Their results go into an ADR.

### 6.3 Commits

**On task branches**, a commit is a checkpoint for one round: the brief, the tests, then each coder
or fix round. The messages follow Conventional Commits, but these commits don't need to be polished,
because squash replaces them.

**The PR title** is the final commit subject, and CI lints it:

```
<type>(<scope>): <imperative summary, ≤ 72 chars, no trailing period>
```

| Field | Rule |
| --- | --- |
| `type` | One of `feat`, `fix`, `perf`, `refactor`, `test`, `docs`, `build`, `ci`, `chore` |
| `scope` | The crate name without its prefix (`abi`, `module`, `engine`), or `repo`, `ci`, `docs`, `xtask`, `deps` |
| Breaking change | `!` after the scope, plus a `BREAKING CHANGE:` footer |

### 6.4 Merging

```
gh pr merge <n> --squash --subject "<PR title> (#<n>)" --body "<why, design refs>

Task: <task-id>"
```

- **What the body carries.** The squash body explains why, with design refs, and ends with the
  `Task:` trailer. Verifier tables stay in the PR comments, not in the commit.
- **The result.** One task becomes one commit on `main`: linear, bisectable, and revertible one
  change at a time.

### 6.5 Tags, status and the changelog

- **Milestone close.** A milestone ends with a lead PR that does three things:
  - updates the plan's status table and exit evidence;
  - regenerates `CHANGELOG.md` with `git cliff`;
  - tags `layer1-m<N>`.

  The plan isn't ticked in each task PR, because that would cause merge conflicts.
- **Layer validated.** When a layer passes its gates, it is tagged `layer1-validated`.
- **Done.** A task is done when its brief is on `main`.
- **Issues** hold only bugs, flakes, follow-ups and the issues that TODOs reference.

---

## 7. CI (GitHub Actions)

- **Every PR and every push to `main`.** `cargo xtask ci` runs on `ubuntu-latest`, the x86-64 Tier-1
  target, with `Swatinem/rust-cache`. Concurrency groups cancel superseded runs, and draft PRs are
  skipped.
- **Also on every PR:** the PR title and attribution lint, `cargo public-api` snapshot checks, and a
  coverage report.
- **Supply chain.** Every action is pinned by commit SHA, and every workflow has least-privilege
  `permissions:`.
- **Run locally or on rented hardware, not CI** (to stay inside the private repository's minute
  budget):
  - fuzzing campaigns;
  - mutation sweeps;
  - G1.3;
  - gate benchmarks.

  Linux-only tests also run in a local Linux VM before their PR.
- **macOS** is the development platform, so every local run already covers it. Scheduled macOS CI
  starts only once the repository is public.
- **Gate numbers** are judged on the reference bare-metal machines, never on CI runners.

---

## 8. Failures

| Failure | Response |
| --- | --- |
| A flaky test | nextest runs with `retries = 0`. A flake is a bug: it gets an issue. `#[ignore]` needs the maintainer's approval. `proptest-regressions/` is committed |
| A red PR CI | A coder fix round, then re-verification |
| A red `main` | Stop dispatching work. Revert by PR, then diagnose |
| A gate fails | The gate's methodology was fixed in an ADR before any numbers existed, and it is never tuned afterwards. A failed gate stops the work that depends on it. A design team lists the options, and the maintainer chooses |
| Lead continuity | After each merge, the lead rewrites a gitignored `.lead/state.md`: the current milestone, tasks in flight, open findings and the next steps |

---

## 9. Definition of done

**A task** is done when all of these hold:

1. The brief is complete, and every acceptance item is checked.
2. The head SHA was verified, and no Blocker or Major finding is open. Minor findings are fixed, or
   waived in writing.
3. CI is green.
4. The lead has read the whole diff.
5. The PR is squash-merged with its `Task:` trailer.

**A milestone** is done when its exit criteria hold and the milestone-close PR has merged.

**A layer** is done when every gate it owns passes on the reference hardware, and the maintainer has
accepted the ADR that declares it validated. The maintainer reads at least one task PR in full per
milestone.
