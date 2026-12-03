# Architecture Decision Records

An ADR records one decision that changes or refines the design, or that grants an exception to the
[engineering standards](../engineering/standards.md). Every ADR follows the same pattern:

- **Name:** `NNNN-short-title.md`, numbered in order.
- **Lifecycle:** proposed, then accepted, rejected or superseded.
- **Immutable once accepted.** A change is a new ADR that supersedes the old one.

## Index

| ADR | Title | Status |
| --- | --- | --- |
| [0001](0001-record-architecture-decisions.md) | Record architecture decisions | Accepted |

## Template

```markdown
# NNNN. <Decision title, imperative>

- Status: proposed | accepted | rejected | superseded by NNNN
- Date: YYYY-MM-DD
- Design refs: architecture.md <IDs>

## Context
The forces at play, with numbers where they exist. What is being decided and why now.

## Decision
The decision in one paragraph, then exact interfaces or rules.

## Alternatives
Each alternative considered and why it lost.

## Consequences
What becomes easier, what becomes harder, what must now be true elsewhere (including
gates and exported constraints).
```
