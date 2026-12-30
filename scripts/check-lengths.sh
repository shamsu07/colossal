#!/usr/bin/env bash
# Fails if a tracked source file has more than 500 lines.
set -euo pipefail
cd "$(dirname "$0")/.."

limit=500

status=0
while IFS= read -r file; do
    lines=$(($(wc -l <"$file")))
    if ((lines > limit)); then
        echo "$file has $lines lines, and $limit are allowed"
        status=1
    fi
done < <(git ls-files '*.rs' '*.ts' '*.js')
exit "$status"
