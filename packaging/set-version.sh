#!/bin/sh
set -eu

cd "$(dirname "$0")/.."
case "$#:${1:-}" in
    1:*[!0-9A-Za-z.-]* | 1: | [!1]*) echo "usage: set-version.sh <x.y.z[-pre]>" >&2; exit 1 ;;
esac
export VERSION="$1"

for manifest in crates/*/Cargo.toml; do
    grep -q '^\[package\]$' "$manifest" || continue
    CRATE=$(basename "$(dirname "$manifest")")
    export CRATE
    perl -0pi -e 's/(^\[package\]\nname = "\Q$ENV{CRATE}\E"\nversion = ")[^"]*/$1$ENV{VERSION}/m or die "$ARGV: version not found\n"' "$manifest"
    perl -0pi -e 's/(\[\[package\]\]\nname = "\Q$ENV{CRATE}\E"\nversion = ")[^"]*/$1$ENV{VERSION}/' \
        Cargo.lock crates/innos-compositor/Cargo.lock crates/innos-ui/Cargo.lock
done
