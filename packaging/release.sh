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

target=${1:-}
if [ -z "$target" ] && [ "$(uname -s)" = Darwin ]; then
    mkdir -p "$out"
    for arch in aarch64 x86_64; do
        cargo build --release --locked -p innos-core --no-default-features --target "$arch-apple-darwin"
        tmp=$(mktemp -d)
        cp "target/$arch-apple-darwin/release/innos" LICENSE "$tmp/"
        archive=innos-macos-$arch.tar.gz
        COPYFILE_DISABLE=1 tar --no-xattrs -C "$tmp" -czf "$out/$archive" innos LICENSE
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
    server) archive=innos-linux-$arch.tar.gz flags= ;;
    desktop) archive=innos-desktop-linux-$arch.tar.gz flags="--no-default-features --features desktop" ;;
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
chmod 755 "$tmp/innos"
cp packaging/innos.service LICENSE "$tmp/"
mkdir -p "$out"
COPYFILE_DISABLE=1 tar --no-xattrs -C "$tmp" -czf "$out/$archive" innos innos.service LICENSE
checksum "$archive"
