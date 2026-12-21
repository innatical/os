#!/bin/sh
# Prepares .smithay: smithay at the commit below, with patches/smithay.patch applied.
# Does nothing when that is already in place. `./scripts/smithay.sh save` writes the edits made in
# .smithay back into the patch.
set -eu
cd "$(dirname "$0")/.."

rev=ac5991ed2ac4280bf2af99003f21279dc7a9275f

if [ "${1:-}" = save ]; then
    git -C .smithay add -A src Cargo.toml
    git -C .smithay diff --cached --binary > patches/smithay.patch
    git -C .smithay reset -q
    echo "$rev $(cksum < patches/smithay.patch)" > .smithay/.git/innos-stamp
    echo "Saved patches/smithay.patch"
    exit 0
fi

stamp="$rev $(cksum < patches/smithay.patch)"
if [ -f .smithay/.git/innos-stamp ] && [ "$(cat .smithay/.git/innos-stamp)" = "$stamp" ]; then
    exit 0
fi

echo "Preparing smithay $rev"
if [ ! -d .smithay/.git ]; then
    git init -q .smithay
    git -C .smithay remote add origin https://github.com/Smithay/smithay
fi
git -C .smithay fetch -q --depth 1 origin "$rev"
git -C .smithay -c advice.detachedHead=false checkout -q -f "$rev"
git -C .smithay clean -qfdx
git -C .smithay apply ../patches/smithay.patch

echo "$stamp" > .smithay/.git/innos-stamp
