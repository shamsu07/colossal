# Changelog

What changed in each release, for operators and for agent authors.

## Compatibility before 1.0.0

- All nodes of a cluster run the same build. Rolling upgrades aren't supported.
- Nodes need [Linux 6.8 or later](docs/linux-checks.md#supported-kernels) on x86-64. macOS is for
  development.
- The journal format is `COLWAL` version 3. A change to it, or to how records are encoded, will be
  listed here with the way to move old data. Tests pin both.
- The protocol between nodes and clients, the Rust API and the command line can change in any
  release.
- An agent's history replays only under the execution profile and module that made it. See the
  [storage guide](docs/storage.md) for what each build can open.

## Unreleased

- Colossal has a new license, the [Functional Source License](README.md#license). You can still run it
  for free, in production too, and build products on it. You can't sell Colossal itself or a hosted
  version of it. Each version moves to Apache 2.0 two years after we publish it. The agents, the
  examples and the documentation stay under Apache 2.0, and so does everything we published before this
  change, including 0.1.0.
- `colossal node --once-endpoints FILE` takes providers that ignore `Idempotency-Key` and would act on
  a repeated call again. A node sends each call to one at most once. If the answer is lost, it holds
  the call.
- `colossal calls` lists, shows and [settles](docs/semantics.md#providers-that-would-act-twice) held
  calls. It needs the new `operator` identity, which each node's `identities` file must list. The
  journal keeps who settled a call, and `colossal replay` prints it.
- `colossal` prints its errors in words, after `error:`.
- A settled call is a new kind of record in the journal, still version 3. 0.1.0 can't open a journal
  that has one.

## 0.1.0

The first release. **Colossal is experimental**: try it, and read what is missing before you rely on it.

**What it does**

- Runs stateful agents, compiled to WebAssembly from Rust or Go, in short steps. An agent that waits
  for a call takes no worker, and carries on from its recorded steps after a crash.
- Keeps every event, result and step in a log that the nodes replicate with Raft. When a leader freezes
  or is cut off, commits go on after about two seconds. Our crash and power-cut tests lost nothing that
  had been acknowledged.
- Runs each tenant's agents in locked-down processes of their own, with no network, files or
  credentials. Their calls go out through a gateway process that has only that tenant's credentials.
- Makes calls over HTTP with a stable `Idempotency-Key`, for up to ten minutes each. It tries passing
  failures again, and tells the agent when a call has failed.
- Shows clients a model's answer [as it arrives](https://github.com/shamsu07/colossal/blob/v0.1.0/docs/semantics.md#watching-a-reply).
- Backs up and restores stopped nodes, and runs an agent's history again offline to check that every
  step gives the same result.

On three small cloud machines it commits 31,600 to 36,200 events a second for 64 clients, and typically
acknowledges the events of a single client in 1.4 ms. The [measurements](https://github.com/shamsu07/colossal/blob/v0.1.0/docs/measurements.md)
say how, and what simulated chat, tool and document agents did under faults.

**What it needs**

- Linux 6.8 or later on x86-64 with Landlock and seccomp, and glibc 2.39 or later, as in Ubuntu 24.04
  and Debian 13. Build it from source on macOS, for development only.
- A hard limit of at least 4,096 open files, and [mutual TLS](https://github.com/shamsu07/colossal/blob/v0.1.0/docs/transport.md)
  for anything beyond one machine.
- Providers that accept an idempotency key and return the first result again.

**What is missing**

- Clients and embedders use the Rust API from source. There is no HTTP interface and no SDK for other
  languages.
- An agent makes one call at a time and has no timers. Nodes get their agents on the command line, so a
  new agent or new code for one needs a restart, and an agent with history can't change its code.
- Nothing on the command line settles a call whose outcome is unknown. The Rust API can.
- All nodes must run the same build, so an upgrade stops the cluster.
- The journal and stores aren't encrypted, and nothing deletes old history unless you pass
  `--keep-history`.

The download holds `colossal`, `colossal-worker` and the licenses of all that is in them. Keep the two
programs in one directory.
