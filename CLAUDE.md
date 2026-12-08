# Colossal

The design lives in [docs/design/architecture.md](docs/design/architecture.md). We build toward
it in small, working increments, stage by stage along [docs/roadmap.md](docs/roadmap.md).

How we write code is in CONTRIBUTING.md, imported here. It is the one source of truth: if a rule
there gets in the way of good work, propose changing the rule rather than breaking it.

@CONTRIBUTING.md

## For agents

- Keep it simple: the smallest code that works, written to a high standard. No speculative
  features, rules or abstractions; add them when a real need shows up.
- Read the module you change, and the modules it uses, before writing code. Match what is there.
- Comments: follow CONTRIBUTING.md strictly. No narration, no restating the code, no notes about
  what changed.
- Before committing, run the checks in CONTRIBUTING.md and update the docs that changed.
- Commit as the repository's configured author, with no AI attribution lines.
- Never commit `review/`.
