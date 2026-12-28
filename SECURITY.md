# Security

Colossal is experimental. Until 1.0.0, fixes go to `main` and into the next release, and older
releases don't get them.

## Report a vulnerability

Please report it privately through
[GitHub's security advisories](https://github.com/shamsu07/colossal/security/advisories/new),
and don't open a public issue for it. Include the release or commit, the OS and kernel, and
the smallest steps that reproduce it. A failing test or simulation seed helps a lot.

## What we treat as a vulnerability

- Agent code that escapes its worker, gets through a boundary's wall or reaches the network.
- A key that reads or does more than its rights allow, or another machine that is accepted without its
  pinned certificate.
- Bytes from a person, a program, a provider, a worker, a gateway or a door that crash a machine or make it apply
  what Raft did not commit.
- A tool's key that leaves the machine for anywhere but that tool, or that an agent sees.

These are known limits, described in the docs:

- On a laptop, a cluster of one machine speaks [plain HTTP](docs/http.md) on 127.0.0.1.
- The macOS sandbox is for development. Production isolation needs a
  [supported Linux kernel](docs/linux-checks.md#supported-kernels) with Landlock and seccomp.
- Whoever can read a machine's files can read all that its agents were told and what they did. Only the keys of tools
  are sealed, with the cluster's key, which lies beside them.
