#!/usr/bin/env bash
# Run locally on one test machine. No remote control or power management.
set -euo pipefail
umask 077

fail() {
    printf '%s\n' "$*" >&2
    exit 1
}

[[ $(uname -s) == Linux ]] || fail "These checks require Linux."
[[ -f Cargo.toml && -f scripts/linux-checks.sh ]] || fail "Run from the checkout root."

[[ $# == 1 ]] || fail "Expected the name of a new trial."
run=$1
[[ $run =~ ^[a-zA-Z0-9][a-zA-Z0-9._-]{0,47}$ ]] || fail "Supply a new trial name of up to 48 characters."
trial=target/linux-checks/$run
export TMPDIR=$PWD/target/linux-checks-tmp CARGO_TARGET_DIR=$PWD/target CARGO_NET_OFFLINE=true
export CARGO_TERM_COLOR=never
unset COLOSSAL_SEED
export COLOSSAL_SEEDS=${COLOSSAL_SEEDS:-200}
[[ $COLOSSAL_SEEDS =~ ^[1-9][0-9]*$ ]] || fail "Set a positive simulation seed count."
mkdir -p "$TMPDIR"

git diff --quiet HEAD -- Cargo.toml Cargo.lock rust-toolchain.toml crates src tests scripts/linux-checks.sh ||
    fail "Commit the changes before collecting results."
mkdir -p target/linux-checks
mkdir "$trial" || fail "Use a fresh trial name for each run."
{
    date -u
    hostname
    printf 'boot UTC %s\n' "$(TZ=UTC uptime -s)"
    uname -srm
    git rev-parse HEAD
    rustc --version --verbose
    cargo --version
    protoc --version
    lscpu
    free -b
    findmnt --target "$trial" --output SOURCE,FSTYPE
    lsblk --output NAME,TYPE,MODEL,SIZE,ROTA
    printf 'simulation seeds 0 through %d\n' "$((COLOSSAL_SEEDS - 1))"
} | tee "$trial/host.log"

cargo build --locked --offline --release --workspace --bins 2>&1 | tee "$trial/build.log"
cargo test --release --locked --offline --workspace --exclude colossal 2>&1 | tee "$trial/crates.log"
grep -Fq 'a_gateway_is_locked_down_when_it_is_ready ... ok' "$trial/crates.log" || fail "Missing successful gateway lock."
cargo test --release --locked --offline --package colossal --test server 2>&1 | tee "$trial/server.log"
grep -Fq 'calls_go_out_as_often_as_they_may_while_everything_dies ... ok' "$trial/server.log" ||
    fail "Missing successful drill of the server."
