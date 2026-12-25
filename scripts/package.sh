#!/usr/bin/env bash
# Packs the Linux programs, with the licenses of all that is in them, as
# target/package/colossal-VERSION-x86_64-linux.tar.gz. They need the glibc of the system that
# builds them, or a later one.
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

cargo build --release --locked --bins --target "$target"
cp "target/$target/release/colossal" "target/$target/release/colossal-worker" LICENSE NOTICE "$package"

# For the agent that the demo embeds, and for crates that come without their license's text.
cp licenses/Apache-2.0.txt "$licenses"
# Rust's library is in the programs, and in that agent.
cp "$(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html" "$licenses/rust-library.html"

cargo tree --package colossal --locked --target "$target" --edges normal --prefix none --format '{p}|{l}' |
    sed -E 's/ \(\*\)$//; s/ v([^ |]+)[^|]*/-\1/' | sort -u | grep -v '^colossal-' >"$licenses/crates.txt"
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
