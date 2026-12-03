#!/bin/sh
set -eu

cd "$(dirname "$0")/.."
case "${1:-}" in
    "" | *[!0-9A-Za-z.-]*) echo "usage: set-version.sh <x.y.z[-pre]>" >&2; exit 1 ;;
esac

VERSION=$1 perl -0pi -e 's/(\A\[package\]\nname = "innos"\nversion = ")[^"]*/$1$ENV{VERSION}/ or die "Cargo.toml: version not found\n"' Cargo.toml
VERSION=$1 perl -0pi -e 's/(\[\[package\]\]\nname = "innos"\nversion = ")[^"]*/$1$ENV{VERSION}/ or die "Cargo.lock: version not found\n"' Cargo.lock
