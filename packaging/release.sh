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

if [ "$(uname -s)" = Darwin ]; then
    [ -f ui/dist/index.html ] || { echo "build the UI into ui/dist first" >&2; exit 1; }
    mkdir -p "$out"
    for arch in aarch64 x86_64; do
        cargo build --release --locked --target "$arch-apple-darwin"
        tmp=$(mktemp -d)
        cp "target/$arch-apple-darwin/release/innos" LICENSE "$tmp/"
        archive=innos-macos-$arch.tar.gz
        COPYFILE_DISABLE=1 tar -C "$tmp" -czf "$out/$archive" innos LICENSE
        rm -rf "$tmp"
        checksum "$archive"
    done
    exit 0
fi

case "$(uname -m)" in
    x86_64 | amd64) platform=linux/amd64 arch=x86_64 ;;
    aarch64 | arm64) platform=linux/arm64 arch=aarch64 ;;
    *) echo "unsupported architecture" >&2; exit 1 ;;
esac
archive=innos-linux-$arch.tar.gz
image=innos-release-build
container=
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"; [ -z "$container" ] || docker rm "$container" >/dev/null' EXIT

docker build --platform "$platform" --target build --file docker/Dockerfile --tag "$image" .
container=$(docker create --platform "$platform" "$image")
docker cp "$container:/innos" "$tmp/innos"
chmod 755 "$tmp/innos"
cp packaging/innos.service LICENSE "$tmp/"
mkdir -p "$out"
COPYFILE_DISABLE=1 tar -C "$tmp" -czf "$out/$archive" innos innos.service LICENSE
checksum "$archive"
