#!/bin/sh
# Prepares .<name>: <repo> at <commit>, with each patch in patches/<name> applied as a commit.
# Does nothing when that is already in place. With save, writes the commits made in .<name> back
# into patches/<name>, one file per commit.
set -eu
cd "$(dirname "$0")/.."

name=$1 repo=$2 rev=$3
dir=.$name
patches=patches/$name
git="git -C $dir -c user.name=innos -c user.email=innos@localhost"

stamp() {
    echo "$rev $(cat "$patches"/*.patch | cksum)"
}

if [ "${4:-}" = save ]; then
    if [ -n "$($git status --porcelain)" ]; then
        echo "Commit your $dir edits first: each commit becomes one patch." >&2
        exit 1
    fi
    rm -f "$patches"/*.patch
    $git format-patch -q --zero-commit --no-signature --no-numbered -o "../$patches" "$rev..HEAD"
    stamp > "$dir/.git/innos-stamp"
    echo "Saved $(ls "$patches" | wc -l | tr -d ' ') patches to $patches"
    exit 0
fi

if [ -f "$dir/.git/innos-stamp" ] && [ "$(cat "$dir/.git/innos-stamp")" = "$(stamp)" ]; then
    exit 0
fi

echo "Preparing $name $rev"
if [ ! -d "$dir/.git" ]; then
    git init -q "$dir"
    git -C "$dir" remote add origin "$repo"
fi
$git fetch -q --depth 1 origin "$rev"
$git -c advice.detachedHead=false checkout -q -f -B innos "$rev"
$git clean -qfdx
$git am -q --committer-date-is-author-date "$PWD/$patches"/*.patch

stamp > "$dir/.git/innos-stamp"
