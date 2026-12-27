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

command_name=${1:-}
run=${2:-}
[[ $run =~ ^[a-zA-Z0-9][a-zA-Z0-9._-]{0,47}$ ]] || fail "Supply a new trial name of up to 48 characters."
trial=target/linux-checks/$run
export TMPDIR=$PWD/target/linux-checks-tmp CARGO_TARGET_DIR=$PWD/target CARGO_NET_OFFLINE=true
export CARGO_TERM_COLOR=never
unset COLOSSAL_LOAD_EXPORT COLOSSAL_LOAD_RESTART COLOSSAL_LOAD_VERIFY COLOSSAL_LOAD_SAVE COLOSSAL_SEED
mkdir -p "$TMPDIR"

runtime_test() {
    cargo test --release --locked --offline --test runtime "$@"
}

benchmark() {
    runtime_test load::load -- --ignored --exact --nocapture
}

check_sources() {
    git diff --quiet HEAD -- Cargo.toml Cargo.lock build.rs rust-toolchain.toml agents crates src tests scripts/linux-checks.sh ||
        fail "Commit the build, workload and runner changes before collecting results."
}

preflight() {
    [[ -n ${COLOSSAL_TEST_NETWORK:-} ]] || fail "Describe the interconnect and client placement in COLOSSAL_TEST_NETWORK."
    check_sources
    mkdir -p target/linux-checks
    mkdir "$trial" || fail "Use a fresh trial name for each run."
    git rev-parse HEAD > "$trial/revision"
    hostname > "$trial/host"
    {
        date -u
        cat "$trial/host"
        printf 'boot UTC %s\n' "$(TZ=UTC uptime -s)"
        uname -srm
        cat "$trial/revision"
        git status --short
        rustc --version --verbose
        cargo --version
        protoc --version
        lscpu
        free -b
        findmnt --target "$trial" --output SOURCE,FSTYPE
        lsblk --output NAME,TYPE,MODEL,SIZE,ROTA
        printf 'network %s\n' "$COLOSSAL_TEST_NETWORK"
    } | tee "$trial/host.log"

    cargo build --locked --offline --release --bins 2>&1 | tee "$trial/build.log"
    runtime_test isolation:: 2>&1 | tee "$trial/isolation.log"
    for drill in an_agent_that_breaks_out_of_wasm_reaches_neither_the_journal_nor_the_network \
                 a_gateway_reaches_neither_the_journal_nor_the_hosts_unix_sockets; do
        grep -Fq "isolation::$drill ... ok" "$trial/isolation.log" || fail "Missing successful $drill drill."
    done
    runtime_test auth:: 2>&1 | tee "$trial/auth.log"
    grep -Fq 'auth::authenticated_nodes_restrict_tenants_and_scope_retries ... ok' "$trial/auth.log"
    local restore_test=network::restoring_all_voters_preserves_authenticated_retries_and_mail
    runtime_test "$restore_test" -- --exact 2>&1 | tee "$trial/restore.log"
    grep -Fq "$restore_test ... ok" "$trial/restore.log" || fail "Missing successful three-voter restore."
    cargo test --release --locked --offline --workspace --exclude colossal 2>&1 | tee "$trial/crates.log"
    grep -Fq 'a_gateway_is_locked_down_when_it_is_ready ... ok' "$trial/crates.log" || fail "Missing successful gateway lock."
    cargo test --release --locked --offline --package colossal --test server 2>&1 | tee "$trial/server.log"
    grep -Fq 'calls_go_out_as_often_as_they_may_while_everything_dies ... ok' "$trial/server.log" ||
        fail "Missing successful drill of the new server."
    export COLOSSAL_SEEDS=${COLOSSAL_SEEDS:-20}
    [[ $COLOSSAL_SEEDS =~ ^[1-9][0-9]*$ ]] || fail "Set a positive simulation seed count."
    printf 'simulation seeds 0 through %d\n' "$((COLOSSAL_SEEDS - 1))" | tee -a "$trial/host.log"
    runtime_test simulation:: 2>&1 | tee "$trial/simulation.log"
    grep -Fq 'simulation::faults_neither_lose_nor_repeat_an_event ... ok' "$trial/simulation.log"
    COLOSSAL_LOAD_EXPORT=1 benchmark 2>&1 | tee "$trial/export.log"
    grep -Fq 'load::load ... ok' "$trial/export.log"
    cp target/load.wasm "$trial/load.wasm"
    sha256sum target/release/colossal target/release/colossal-worker "$trial/load.wasm" > "$trial/build.sha256"
    cat "$trial/build.sha256"
    sync target/release/colossal target/release/colossal-worker "$trial"/* "$trial" target/linux-checks
}

check_tls() {
    local dir=$1 file
    [[ $dir == target/* && $dir != *'/../'* && $dir != */.. ]] || fail "Use TLS directories under target/."
    for file in identities cert.pem key.pem ca.pem; do
        [[ -s $dir/$file ]] || fail "Missing TLS file $dir/$file."
    done
}

configure() {
    depth=$1
    tenants=$2
    [[ $depth == 0 || $depth == 3 ]] || fail "Depth must be 0 or 3."
    [[ $tenants =~ ^[1-8]$ ]] || fail "Use 1 to 8 tenants."
    [[ -s $trial/build.sha256 ]] || fail "Run preflight for this trial first."
    check_sources
    [[ $(hostname) == "$(cat "$trial/host")" ]] || fail "This trial was prepared on another host."
    [[ $(git rev-parse HEAD) == "$(cat "$trial/revision")" ]] || fail "Revision changed after preflight."
    sha256sum --check "$trial/build.sha256"
    IFS=, read -r -a addresses <<< "${COLOSSAL_LOAD_NODES:-}"
    [[ ${#addresses[@]} == 3 ]] || fail "Set COLOSSAL_LOAD_NODES to three IPv4:port addresses in node ID order."
    [[ $COLOSSAL_LOAD_NODES == "${addresses[0]},${addresses[1]},${addresses[2]}" ]] || fail "Malformed node list."
    membership=
    for i in 0 1 2; do
        address=${addresses[i]}
        [[ $address =~ ^([0-9]{1,3}\.){3}[0-9]{1,3}:[1-9][0-9]{0,4}$ ]] || fail "Expected IPv4:port."
        host=${address%:*}
        IFS=. read -r -a octets <<< "$host"
        for octet in "${octets[@]}"; do
            [[ $octet != 0?* ]] && ((octet <= 255)) || fail "Invalid IPv4 address."
        done
        ((${address##*:} <= 65535)) || fail "Invalid port."
        [[ $host != 127.* && $host != 0.* ]] && ((octets[0] < 224)) || fail "Use independent unicast hosts."
        for ((j=0; j<i; j++)); do
            [[ $host != "${addresses[j]%:*}" ]] || fail "Use distinct host addresses."
        done
        membership+="${membership:+,}$((i+1))=$address"
    done
    topology="$membership depth=$depth tenants=$tenants"
}

serve() {
    local node=$1
    [[ $node =~ ^[1-3]$ ]] || fail "Node ID must be 1, 2 or 3."
    check_tls "${COLOSSAL_NODE_TLS:-}"
    local data=$trial/node-$node
    if [[ $command_name == start ]]; then
        mkdir "$data" || fail "This node directory already exists. Use restart for recovery."
        printf '%s\n' "$topology" > "$trial/node-$node.topology"
    else
        [[ -s $data/journal ]] || fail "No original journal. Refusing to initialize a replacement."
        [[ $(cat "$trial/node-$node.topology") == "$topology" ]] || fail "Node topology changed."
    fi
    local agents=()
    for ((agent=1; agent<=1000; agent++)); do
        agents+=("$agent:$((1 + (agent-1) % tenants)):$trial/load.wasm")
    done
    local log=$trial/node-$node.log
    printf '%s %s host=%s boot_utc=%s queues=%s syncs=%s %s\n' "$(date -u)" "$command_name" "$(hostname)" \
        "$(TZ=UTC uptime -s)" "${COLOSSAL_QUEUE_SAMPLES:-0}" "${COLOSSAL_SYNC_SAMPLES:-0}" "$topology" | tee -a "$log"
    sync "$log" "$trial/node-$node.topology" "$data" "$trial"
    exec target/release/colossal node "$data" "$node" "$depth" "$membership" \
        --tls "$COLOSSAL_NODE_TLS" "${agents[@]}" >> "$log" 2>&1
}

client() {
    IFS=, read -r -a dirs <<< "${COLOSSAL_LOAD_TLS:-}"
    [[ ${#dirs[@]} == "$tenants" ]] || fail "Set COLOSSAL_LOAD_TLS to one comma-separated client directory per tenant."
    for dir in "${dirs[@]}"; do check_tls "$dir"; done
    export COLOSSAL_LOAD_DEPTH=$depth COLOSSAL_LOAD_TENANTS=$tenants
    local output=$trial/client
    if [[ $command_name == load ]]; then
        mkdir "$output" || fail "A load has already started for this trial."
        printf '%s\n' "$topology" > "$output/topology"
        printf '%s %s clients=%s seconds=%s rounds=%s warm=%s\n' "$(date -u)" "$topology" \
            "${COLOSSAL_LOAD_CLIENTS:-1,4,16,64}" "${COLOSSAL_LOAD_SECONDS:-5}" \
            "${COLOSSAL_LOAD_ROUNDS:-1}" "${COLOSSAL_LOAD_WARM:-0}" | tee "$output/load.log"
        local status=0
        COLOSSAL_LOAD_SAVE="$output/counts" benchmark 2>&1 | tee -a "$output/load.log" || status=$?
        [[ -s $output/counts ]] || fail "No saved acknowledgement counts."
        sha256sum "$output/counts" > "$output/counts.sha256"
        sync "$output/counts" "$output/counts.sha256" "$output/topology" "$output/load.log" "$output" "$trial"
        return "$status"
    else
        [[ $(cat "$output/topology") == "$topology" ]] || fail "Client topology changed."
        sha256sum --check "$output/counts.sha256"
        local log
        log=$(mktemp "$output/verify-XXXXXXXX.log")
        printf '%s %s\n' "$(date -u)" "$topology" | tee "$log"
        COLOSSAL_LOAD_VERIFY="$output/counts" benchmark 2>&1 | tee -a "$log"
        grep -Eq 'verified [1-9][0-9]* inputs after restart' "$log" || fail "No verification evidence."
    fi
}

case $command_name in
    preflight) [[ $# == 2 ]] || fail "Expected preflight RUN."; preflight ;;
    start|restart)
        [[ $# == 5 ]] || fail "Expected $command_name RUN NODE_ID DEPTH TENANTS."
        configure "$4" "$5"
        serve "$3"
        ;;
    load|verify)
        [[ $# == 4 ]] || fail "Expected $command_name RUN DEPTH TENANTS."
        configure "$3" "$4"
        client
        ;;
    *) fail "Choose preflight, start, restart, load or verify. See docs/linux-checks.md." ;;
esac
