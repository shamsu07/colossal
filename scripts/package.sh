#!/usr/bin/env bash
# Builds all that a machine and an author of agents need, and packs it with the licenses of what is in
# it, as target/package/colossal-VERSION-x86_64-linux.tar.gz. The library for agents is beside that too,
# as target/package/colossal.tgz. The programs need the glibc of the system that builds them, or a later one.
set -euo pipefail
cd "$(dirname "$0")/.."

fail() {
    printf '%s\n' "$*" >&2
    exit 1
}

target=x86_64-unknown-linux-gnu
version=$(cargo pkgid | sed 's/.*[#@]//')
name=colossal-$version-x86_64-linux
package=$PWD/target/package/$name
licenses=$package/licenses
rm -rf "$package"
mkdir -p "$licenses"

# Built together with the others, the worker would have the compiler in it that only `colossal` needs.
cargo build --release --locked --bins --target "$target" --package colossal-worker
cargo build --release --locked --bins --target "$target" \
    --package colossal --package colossal-gateway --package colossal-door
for program in colossal worker gateway door; do
    cp "target/$target/release/$program" "$package"
done

# The engine's build uses the library's packages, and the library packs the engine.
(cd sdk && npm ci --ignore-scripts)
(cd engine && quickjs/build.sh && npm ci --ignore-scripts && node rig/strangers/fetch.js && node build.js)
(cd sdk && npm pack --pack-destination "$package")
mv "$package"/colossal-*.tgz "$package/colossal.tgz"
cp "$package/colossal.tgz" "$package/.."
cp engine/target/engine.wasm engine/target/adapter.js LICENSE NOTICE "$package"

# For crates that come without their license's text.
cp licenses/Apache-2.0.txt "$licenses"
# Rust's library is in the programs.
cp "$(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html" "$licenses/rust-library.html"
cp -R engine/target/licenses "$licenses/engine"

cargo tree --workspace --locked --target "$target" --edges normal --prefix none --format '{p}|{l}' |
    sed -E 's/ \(\*\)$//; s/ v([^ |]+)[^|]*/-\1/' | sort -u | grep -vE '^(colossal-|$)' >"$licenses/crates.txt"
while IFS='|' read -r crate license; do
    cd "${CARGO_HOME:-$HOME/.cargo}"/registry/src/*/"$crate"
    mapfile -t files < <(find . -type f -regextype posix-extended \
        -iregex '.*/(licen[sc]e|notice|copying|copyright|unlicense)[^/]*')
    if ((${#files[@]})); then
        mkdir "$licenses/$crate"
        cp --parents --target-directory "$licenses/$crate" "${files[@]}"
    elif [[ $license != *Apache-2.0* ]]; then
        # The package has the text of Apache 2.0.
        fail "$crate has no license file: $license"
    fi
done <"$licenses/crates.txt"

cd "$package/.."
tar --create --gzip --owner=0 --group=0 --file "$name.tar.gz" "$name"
echo "$PWD/$name.tar.gz"
