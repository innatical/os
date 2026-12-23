#!/bin/sh
set -eu

cd "$(dirname "$0")/.."
out=target/dist

checksum() {
    if command -v sha256sum >/dev/null 2>&1; then
        (cd "$out" && sha256sum "$1" >"$1.sha256")
    else
        (cd "$out" && shasum -a 256 "$1" >"$1.sha256")
    fi
}

sha256() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | cut -d ' ' -f 1
    else
        shasum -a 256 "$1" | cut -d ' ' -f 1
    fi
}

server_ui() {
    cdn=https://cdn.innatical.com/releases/os/server-ui
    version=${INNOS_SERVER_UI:-}
    if [ -z "$version" ]; then
        if ! version=$(curl -fsS --retry 3 "$cdn/channels/stable.json" | jq -er .version); then
            echo "warning: couldn't find the released server interface, so servers will download it" >&2
            return 0
        fi
    fi
    base=$cdn/$version
    dir=$1/server-ui
    mkdir -p "$dir/files"
    curl -fsS --retry 3 -o "$dir/manifest.json" "$base/manifest.json"
    curl -fsS --retry 3 -o "$dir/manifest.json.sig" "$base/manifest.json.sig"
    jq -r '.files | to_entries[] | "\(.key) \(.value.sha256)"' "$dir/manifest.json" | while read -r name hash; do
        case "$name" in
            "" | */* | .*) echo "unsafe file in the server interface: $name" >&2; exit 1 ;;
        esac
        curl -fsS --retry 3 -o "$dir/files/$name" "$base/$name"
        if [ "$(sha256 "$dir/files/$name")" != "$hash" ]; then
            echo "$name doesn't match the server interface manifest" >&2
            exit 1
        fi
    done
}

target=${1:-}
if [ -z "$target" ] && [ "$(uname -s)" = Darwin ]; then
    mkdir -p "$out"
    ./scripts/base2histogram.sh
    for arch in aarch64 x86_64; do
        cargo build --release --locked -p innos-cli --target "$arch-apple-darwin"
        tmp=$(mktemp -d)
        cp "target/$arch-apple-darwin/release/inn" "$tmp/inn"
        cp LICENSE "$tmp/"
        archive=innos-macos-$arch.tar.gz
        COPYFILE_DISABLE=1 tar --no-xattrs -C "$tmp" -czf "$out/$archive" inn LICENSE
        rm -rf "$tmp"
        checksum "$archive"
    done
    exit 0
fi

case "${target:-linux-$(uname -m)}" in
    linux-x86_64 | linux-amd64) platform=linux/amd64 arch=x86_64 ;;
    linux-aarch64 | linux-arm64) platform=linux/arm64 arch=aarch64 ;;
    *) echo "usage: [INNOS_FLAVOR=desktop] release.sh [linux-x86_64 | linux-aarch64]" >&2; exit 1 ;;
esac
case "${INNOS_FLAVOR:-server}" in
    server) archive=innos-server-linux-$arch.tar.gz flags="-p innos-server" ;;
    desktop) archive=innos-desktop-linux-$arch.tar.gz flags="-p innos-desktop --bin innos" ;;
    *) echo "INNOS_FLAVOR is server or desktop" >&2; exit 1 ;;
esac
image=innos-release-build
container=
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"; [ -z "$container" ] || docker rm "$container" >/dev/null' EXIT

if [ "$(docker info --format '{{.Architecture}}')" = "$arch" ]; then
    docker build --platform "$platform" --target build --file docker/Dockerfile \
        --build-arg INNOS_VERSION="${INNOS_VERSION:-}" --build-arg CARGO_FLAGS="$flags" --tag "$image" .
    container=$(docker create --platform "$platform" "$image")
else
    docker build --target cross --file docker/Dockerfile --build-arg ARCH="$arch" \
        --build-arg INNOS_VERSION="${INNOS_VERSION:-}" --build-arg CARGO_FLAGS="$flags" --tag "$image" .
    container=$(docker create "$image")
fi
docker cp "$container:/innos" "$tmp/innos"
docker cp "$container:/inn" "$tmp/inn"
chmod 755 "$tmp/innos" "$tmp/inn"
cp packaging/innos.service LICENSE "$tmp/"
files="innos inn innos.service LICENSE"
if [ "${INNOS_FLAVOR:-server}" = server ] && [ -n "${INNOS_SERVER_UI_DEV:-}" ]; then
    cp -R "$INNOS_SERVER_UI_DEV" "$tmp/server-ui-dev"
    files="$files server-ui-dev"
elif [ "${INNOS_FLAVOR:-server}" = server ]; then
    server_ui "$tmp"
    [ ! -d "$tmp/server-ui" ] || files="$files server-ui"
fi
mkdir -p "$out"
COPYFILE_DISABLE=1 tar --no-xattrs -C "$tmp" -czf "$out/$archive" $files
checksum "$archive"
