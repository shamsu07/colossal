#!/usr/bin/env bash
# Fails if a tracked source file has more than 500 lines.
set -euo pipefail
cd "$(dirname "$0")/.."

limit=500
# Step 3 of docs/roadmap.md replaces these. Take a file out once it fits.
exceptions='
src/agent.rs
src/gateway.rs
src/node.rs
src/node/server.rs
src/node/server/persistence_tests.rs
src/node/tests.rs
src/partition/channels.rs
src/runtime.rs
src/store.rs
src/worker.rs
tests/runtime/gateway.rs
tests/runtime/load.rs
tests/runtime/simulation.rs
'

status=0
while IFS= read -r file; do
    lines=$(($(wc -l <"$file")))
    if grep -Fxq "$file" <<<"$exceptions"; then
        if ((lines <= limit)); then
            echo "$file has $lines lines now: take it out of the exceptions in $0"
            status=1
        fi
    elif ((lines > limit)); then
        echo "$file has $lines lines, and $limit are allowed"
        status=1
    fi
done < <(git ls-files '*.rs' '*.ts' '*.js')
exit "$status"
