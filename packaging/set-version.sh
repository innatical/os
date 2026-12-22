#!/bin/sh
set -eu

cd "$(dirname "$0")/.."
case "${1:-}" in
    "" | *[!0-9A-Za-z.-]*) echo "usage: set-version.sh <x.y.z[-pre]> [<crate>...]" >&2; exit 1 ;;
esac
version=$1
shift
[ $# -gt 0 ] || set -- innos-core

for crate in "$@"; do
    case "$crate" in
        innos-compositor) lock=crates/innos-compositor/Cargo.lock ;;
        innos-installer | innos-ui | innos-ui-client | innos-desktop-ui | innos-server-ui) lock=crates/innos-ui/Cargo.lock ;;
        *) lock=Cargo.lock ;;
    esac
    VERSION=$version CRATE=$crate perl -0pi -e 's/(^\[package\]\nname = "\Q$ENV{CRATE}\E"\nversion = ")[^"]*/$1$ENV{VERSION}/m or die "crates/$ENV{CRATE}\/Cargo.toml: version not found\n"' "crates/$crate/Cargo.toml"
    VERSION=$version CRATE=$crate LOCK=$lock perl -0pi -e 's/(\[\[package\]\]\nname = "\Q$ENV{CRATE}\E"\nversion = ")[^"]*/$1$ENV{VERSION}/ or die "$ENV{LOCK}: $ENV{CRATE} not found\n"' "$lock"
done
