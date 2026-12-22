# Changelog

Colossal has no releases yet. This file starts with what the first one will contain, and each
release will list what changed for operators and for agent authors.

## Compatibility before 1.0.0

- All nodes of a cluster run the same build. Rolling upgrades aren't supported.
- The journal format is `COLWAL` version 2. A change to it, or to how records are encoded, will be
  listed here with the way to move old data. Tests pin both.
- The protocol between nodes and clients, the Rust API and the command line can change in any
  release.
- An agent's history replays only under the execution profile and module that made it. See the
  [storage guide](docs/storage.md) for what each build can open.

## Unreleased

- A follower that is briefly behind catches up from the leader's log. It used to need a copy of the
  whole store after any compaction.
- The journal ends in zeros and marks each batch. This build opens the version 2 journals that
  earlier builds wrote, but those builds refuse a journal this one has opened.
- Commits are faster under load: ready sockets only, buffered store writes, and compaction that no
  longer reads the journal back. The [measurements](docs/measurements.md) have the numbers.
- `colossal` with no arguments prints its usage. The demo is `colossal demo`, and it runs in a
  directory of its own.
