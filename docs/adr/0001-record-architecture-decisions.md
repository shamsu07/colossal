# 0001. Record architecture decisions

- Status: accepted
- Date: 2026-12-03
- Design refs: architecture.md (all)

## Context

Colossal is being built from a design that is still theoretical, and it will change as gates are
measured. Code written by many agents has to stay consistent with that design. Each change to the
design needs a durable reason that reviewers can check.

## Decision

Every decision that changes or refines `docs/design/architecture.md` gets an ADR in `docs/adr/`.
So does every exception to `docs/engineering/standards.md`. Code that would diverge from the design
waits for its ADR to be accepted. Accepted ADRs are never edited; a later ADR supersedes them.

## Alternatives

- **Recording decisions only in PR descriptions.** They are hard to find, and they are not reviewed
  as decisions.
- **Editing the design document in place, with no record.** The reasons are lost, and so is the
  history of what was tried.

## Consequences

- **What it costs:** design changes become slower to make, but they can always be explained.
- **Verifier rule:** verifiers treat undocumented divergence from the design as a blocker.
