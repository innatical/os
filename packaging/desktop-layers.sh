#!/bin/sh
# Copies the image layers out of a desktop ISO as the release's files, innos-desktop-<arch>-<layer>, and writes
# their order, bottom first, to <out>/innos-desktop-<arch>.layers. Needs xorriso.
#   desktop-layers.sh <iso> <arch> <out>
set -eu
[ $# = 3 ] || { echo "usage: desktop-layers.sh <iso> <arch> <out>" >&2; exit 2; }
iso=$1 arch=$2 out=$3
live=$(mktemp -d)
trap 'rm -rf "$live"' EXIT
xorriso -osirrox on -indev "$iso" -extract /live "$live" >/dev/null 2>&1
if [ -s "$live/filesystem.module" ]; then
    layers=$(cat "$live/filesystem.module")
else
    layers=$(cd "$live" && ls -- *.squashfs | sort)
fi
mkdir -p "$out"
: > "$out/innos-desktop-$arch.layers"
for layer in $layers; do
    [ -f "$live/$layer" ] || continue
    case "$layer" in *.squashfs) ;; *) echo "$iso lists a layer called $layer" >&2; exit 1 ;; esac
    cp "$live/$layer" "$out/innos-desktop-$arch-$layer"
    echo "$layer" >> "$out/innos-desktop-$arch.layers"
done
[ -s "$out/innos-desktop-$arch.layers" ] || { echo "$iso has no layers" >&2; exit 1; }
cat "$out/innos-desktop-$arch.layers"
