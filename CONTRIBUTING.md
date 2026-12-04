# Contributing to Colossal

Colossal is a runtime that runs millions of untrusted, stateful AI agents on few machines. Each
agent is a WebAssembly module that runs in short, deterministic steps inside a sandbox. The
[README](README.md) lists the principles and the main documents.

## Status

Colossal is pre-release and not ready for use. Layer 1, the execution layer, is in progress; the
[Layer 1 plan](docs/plan/layer-1.md) has its status.

## Setting up

1. Install Rust with [rustup](https://rustup.rs). rustup installs the toolchain pinned in
   `rust-toolchain.toml` the first time you run `cargo` in the repository.
2. Install cargo-nextest, which runs the tests:

   ```sh
   cargo install --locked cargo-nextest
   ```

## Checking a change

```sh
cargo xtask ci
```

[Standards §10](docs/engineering/standards.md#10-enforcement) lists the checks it runs.

## Proposing a change

### Bugs

A bug goes in an issue, through the bug form. A flaky test is a bug too, and has its own form.

### Design and standards changes

Any change to the design or the standards starts as an Architecture Decision Record (ADR). Open a
pull request that adds a proposed ADR, written from the template in
[docs/adr/README.md](docs/adr/README.md). The maintainer decides whether to accept it
([workflow §1.1](docs/engineering/workflow.md#11-decision-rights)).

### Code changes

A code change goes in a pull request that follows [workflow.md](docs/engineering/workflow.md), with
code written to [standards.md](docs/engineering/standards.md).

## Licensing of contributions

Colossal is licensed under the [Apache License, Version 2.0](LICENSE). Under section 5 of that
license, anything you submit for inclusion is licensed under the same terms (inbound = outbound).
There is no contributor license agreement (CLA), and commits need no Developer Certificate of
Origin (DCO) sign-off.

## AI assistance

Colossal is developed with AI assistance, under the same [standards](docs/engineering/standards.md)
as code written by people. Agents work in the roles of
[workflow §1](docs/engineering/workflow.md#1-roles) and start from [CLAUDE.md](CLAUDE.md).
