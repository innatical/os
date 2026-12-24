#!/bin/sh
# Publishes a server or desktop release from <dist> with innship, and mirrors it to the GitHub release. A server
# release pins install.sh to it, and has the CLI that `inn add os` installs from the GitHub release.
# A desktop release is its ISOs and image layers, which innship stores in chunks.
#   publish.sh <server | desktop> <tag> <dist>
set -eu
cd "$(dirname "$0")/.."
[ $# = 3 ] || { echo "usage: publish.sh <server | desktop> <tag> <dist>" >&2; exit 2; }
flavor=$1 tag=$2 dist=$3
case "$flavor" in server | desktop) ;; *) echo "$flavor isn't server or desktop" >&2; exit 2 ;; esac
version=${tag#v}
version=${version%%+*}
releases=https://cdn.innatical.com/releases/os/$flavor/$version

sha256() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | cut -d ' ' -f 1
    else
        shasum -a 256 "$1" | cut -d ' ' -f 1
    fi
}

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

if [ "$flavor" = desktop ]; then
    set --
    layers='{}'
    for list in "$dist"/innos-desktop-*.layers; do
        [ -f "$list" ] || { echo "$dist has no image layers" >&2; exit 1; }
        arch=$(basename "$list" .layers)
        arch=${arch#innos-desktop-}
        for layer in $(cat "$list"); do
            set -- "$@" "$dist/innos-desktop-$arch-$layer"
        done
        layers=$(printf '%s' "$layers" | jq -c --arg arch "$arch" --rawfile list "$list" '.[$arch] = ($list | split("\n") | map(select(. != "")))')
    done
    for file in "$@" "$dist"/innos-desktop-*.iso; do
        [ -f "$file" ] || { echo "$file is missing" >&2; exit 1; }
    done
    innship --project desktop publish --version "$version" --github-release "$tag" --meta "layers=$layers" \
        "$@" "$dist"/innos-desktop-*.iso
    exit 0
fi

for build in macos-aarch64 macos-x86_64 linux-aarch64 linux-x86_64; do
    [ -f "$dist/innos-cli-$build" ] || { echo "$dist/innos-cli-$build is missing" >&2; exit 1; }
done
(cd "$dist" && sha256sum innos-cli-macos-* innos-cli-linux-*) > "$work/innos-cli-SHA256SUMS"

set -- "$dist"/innos-server-linux-*.tar.gz
checksums=
for file in "$@"; do
    [ -f "$file" ] || { echo "$file is missing" >&2; exit 1; }
    checksums="$checksums$(basename "$file"):$(sha256 "$file") "
done
sed -e "s|^RELEASES=.*|RELEASES=$releases|" -e "s|^CHECKSUMS=.*|CHECKSUMS=\"${checksums% }\"|" install.sh > "$work/install.sh"
grep -qx "RELEASES=$releases" "$work/install.sh"
grep -q '^CHECKSUMS="innos-' "$work/install.sh"
innship --project server publish --version "$version" --github-release "$tag" "$work/install.sh" "$@"
gh release upload "$tag" --clobber "$dist"/innos-cli-* "$work/innos-cli-SHA256SUMS"
