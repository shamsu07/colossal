# Contributing to Colossal

Colossal is a runtime that runs millions of untrusted, stateful AI agents on few machines. Each
agent is a WebAssembly module that runs in short, deterministic steps inside a sandbox. The
[README](README.md) gives the principles and links every design and process document.

## Status

Colossal is pre-release, and nothing here is ready for use. The design is complete. Layer 1, the
execution layer, is being built in the order set by the [Layer 1 plan](docs/plan/layer-1.md).

## Setting up

1. Install Rust with [rustup](https://rustup.rs). `rust-toolchain.toml` pins the exact Rust
   release, with its components and targets. rustup installs it the first time you run `cargo` in
   the repository.
2. Install the cargo tools that the checks use:

   ```sh
   cargo install --locked cargo-nextest
   ```

## Checking a change

```sh
cargo xtask ci
```

This runs every automated check that CI runs on a pull request, in the same order.
[Standards §10](docs/engineering/standards.md#10-enforcement) lists what each check enforces.

## Proposing a change

### Bugs

A bug goes in an issue, through the bug form. A flaky test is a bug too, and has its own form.

### Design and standards changes

A new feature, or any other change to the design or the standards, starts as an Architecture
Decision Record (ADR). Open a pull request that adds a proposed ADR, written from the template in
[docs/adr/README.md](docs/adr/README.md). The maintainer decides whether to accept it
([workflow §1.1](docs/engineering/workflow.md#11-decision-rights)).

### Code changes

A code change goes in a pull request that follows [workflow.md](docs/engineering/workflow.md), with
code written to [standards.md](docs/engineering/standards.md). The pull request template asks for
what the workflow requires.

## Licensing of contributions

Colossal is licensed under the [Apache License, Version 2.0](LICENSE). Under section 5 of that
license, anything you submit for inclusion is licensed under the same terms (inbound = outbound).
There is no contributor license agreement (CLA), and commits need no Developer Certificate of
Origin (DCO) sign-off.

## AI assistance

Colossal is developed with AI assistance: most of its code is written by AI agents, in the roles
[workflow §1](docs/engineering/workflow.md#1-roles) defines, under the same
[standards](docs/engineering/standards.md) as code written by people. Agents start from
[CLAUDE.md](CLAUDE.md).
