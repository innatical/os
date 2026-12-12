#!/bin/sh
# Prepares .gpui: the gpui repo at the version Cargo.toml pins, with patches/gpui.patch applied.
# Does nothing when that is already in place. `./scripts/gpui.sh save` writes the edits made in
# .gpui back into the patch.
set -eu
cd "$(dirname "$0")/.."

version=$(sed -n 's/^gpui = .*version = "=\([^"]*\)".*/\1/p' crates/innos-ui/Cargo.toml)

if [ "${1:-}" = save ]; then
    git -C .gpui add -A crates
    git -C .gpui diff --cached --binary > patches/gpui.patch
    git -C .gpui reset -q
    echo "$version $(cksum < patches/gpui.patch)" > .gpui/.git/innatical-stamp
    echo "Saved patches/gpui.patch"
    exit 0
fi

stamp="$version $(cksum < patches/gpui.patch)"
if [ -f .gpui/.git/innatical-stamp ] && [ "$(cat .gpui/.git/innatical-stamp)" = "$stamp" ]; then
    exit 0
fi

echo "Preparing gpui $version"
if [ -d .gpui/.git ] && [ "$(git -C .gpui remote get-url origin)" != https://github.com/zed-industries/gpui ]; then
    rm -rf .gpui
fi
if [ ! -d .gpui/.git ]; then
    git init -q .gpui
    git -C .gpui remote add origin https://github.com/zed-industries/gpui
fi
git -C .gpui fetch -q --depth 1 --filter=blob:none origin tag "v$version"
git -C .gpui -c advice.detachedHead=false checkout -q -f "v$version"
git -C .gpui clean -qfdx
git -C .gpui apply ../patches/gpui.patch

echo "$stamp" > .gpui/.git/innatical-stamp
