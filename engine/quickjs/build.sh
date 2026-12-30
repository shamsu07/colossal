#!/bin/sh
# Builds engine/target/engine.wasm from pinned sources. engine/README.md says what is in it.
set -eu
cd "$(dirname "$0")"
out=../target
mkdir -p "$out/sources" "$out/licenses"

fetch() { # url, sha256: prints the path
    file="$out/sources/${1##*/}"
    [ -f "$file" ] || { curl -sfL --retry 5 -o "$file.part" "$1" && mv "$file.part" "$file"; }
    echo "$2  $file" | shasum -a 256 -c - >&2
    echo "$file"
}

case "$(uname -sm)" in
"Darwin arm64")
    sdk_name=arm64-macos
    sdk_sum=257b6c4cf1fa06006418c59e7c53a5ccf7d7020a8f18698ddef5550c17db3109
    ;;
"Linux x86_64")
    sdk_name=x86_64-linux
    sdk_sum=92848e3c1e3ba924d88489232ab916af7e7ff143ae9dd5f0e437ee0ba4e88d72
    ;;
*)
    echo "no pinned wasi-sdk for $(uname -sm)" >&2
    exit 1
    ;;
esac
sdk_archive=$(fetch "https://github.com/WebAssembly/wasi-sdk/releases/download/wasi-sdk-35/wasi-sdk-35.0-$sdk_name.tar.gz" "$sdk_sum")
quickjs_archive=$(fetch https://github.com/quickjs-ng/quickjs/releases/download/v0.19.0/quickjs-amalgam.zip \
    755a7a2f1c432402e31d7b7e903be09ce30d73a3be6ed4c9f219e1c0621946c7)

if [ ! -f "$out/wasi-sdk/VERSION" ]; then
    mkdir -p "$out/wasi-sdk"
    tar xzf "$sdk_archive" -C "$out/wasi-sdk" --strip-components 1
fi
rm -rf "$out/quickjs"
unzip -q "$quickjs_archive" -d "$out/quickjs"
patch -s -d "$out/quickjs" -p1 < async-context.patch

# The archive of wasi-sdk has no notices of the C library that ends up in the engine.
cp ../licenses/*.txt "$out/licenses"
# QuickJS has those of all its authors in its source, in the comments before their parts.
awk '/^\/\*/ { notice = ""; is_notice = 0; is_comment = 1 }
    is_comment { notice = notice $0 "\n"; if (/Copyright/) is_notice = 1 }
    /\*\// { if (is_notice && !seen[notice]++) print notice; is_comment = is_notice = 0 }' \
    "$out/quickjs/quickjs-amalgam.c" > "$out/licenses/quickjs-ng.txt"

# The memory comes from outside, so that a saved start is nothing but memory.
"$out/wasi-sdk/bin/clang" --target=wasm32-wasip1 -mexec-model=reactor -O2 -DNDEBUG -D_GNU_SOURCE \
    -I "$out/quickjs" -o "$out/engine.wasm" engine.c no_wasi.c "$out/quickjs/quickjs-amalgam.c" \
    -Wl,--import-memory,--export-memory,--stack-first,-z,stack-size=1048576,--strip-debug
ls -l "$out/engine.wasm"
