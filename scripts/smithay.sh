#!/bin/sh
# Prepares .smithay: smithay at the commit below, with each patch in patches/smithay applied as a commit.
# Does nothing when that is already in place. `./scripts/smithay.sh save` writes the commits made in
# .smithay back into patches/smithay, one file per commit.
set -eu
cd "$(dirname "$0")/.."

rev=ac5991ed2ac4280bf2af99003f21279dc7a9275f
patches=patches/smithay
git="git -C .smithay -c user.name=innos -c user.email=innos@localhost"

stamp() {
    echo "$rev $(cat "$patches"/*.patch | cksum)"
}

if [ "${1:-}" = save ]; then
    if [ -n "$($git status --porcelain)" ]; then
        echo "Commit your .smithay edits first: each commit becomes one patch." >&2
        exit 1
    fi
    rm -f "$patches"/*.patch
    $git format-patch -q --zero-commit --no-signature --no-numbered -o "../$patches" "$rev..HEAD"
    stamp > .smithay/.git/innos-stamp
    echo "Saved $(ls "$patches" | wc -l | tr -d ' ') patches to $patches"
    exit 0
fi

if [ -f .smithay/.git/innos-stamp ] && [ "$(cat .smithay/.git/innos-stamp)" = "$(stamp)" ]; then
    exit 0
fi

echo "Preparing smithay $rev"
if [ ! -d .smithay/.git ]; then
    git init -q .smithay
    git -C .smithay remote add origin https://github.com/Smithay/smithay
fi
$git fetch -q --depth 1 origin "$rev"
$git -c advice.detachedHead=false checkout -q -f -B innos "$rev"
$git clean -qfdx
$git am -q --committer-date-is-author-date "$PWD/$patches"/*.patch

stamp > .smithay/.git/innos-stamp
