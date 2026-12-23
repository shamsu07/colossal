# Security

Colossal is experimental. Until 1.0.0, fixes go to `main` and into the next release, and older
releases don't get them.

## Report a vulnerability

Please report it privately through
[GitHub's security advisories](https://github.com/shamsu07/colossal/security/advisories/new),
and don't open a public issue for it. Include the release or commit, the OS and kernel, and
the smallest steps that reproduce it. A failing test or simulation seed helps a lot.

## What we treat as a vulnerability

- Agent code that escapes its worker, reads another tenant's data or reaches the network.
- A client that reads, sends or grants outside its tenant, or a peer that is accepted without its
  pinned key.
- Bytes from a client, peer, worker or gateway that crash a node or make it apply work that Raft
  did not commit.
- Credentials that leave the node or the tenant's gateway.

These are known limits, described in the docs:

- Plaintext loopback trusts every local process. See [transport](docs/transport.md).
- The [resource limits](docs/limits.md) count logical bytes and don't cap a process's memory.
- The macOS sandbox is for development. Production isolation needs a
  [supported Linux kernel](docs/linux-checks.md#supported-kernels) with Landlock and seccomp.
- Anyone with an operator's access to a node's files can read its journal and stores. Neither is
  encrypted.
