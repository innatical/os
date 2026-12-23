#!/bin/sh
set -eu

cd "$(dirname "$0")/.."
case "$(docker info --format '{{.Architecture}}')" in
    aarch64 | arm64) target=aarch64-unknown-linux-musl ;;
    x86_64 | amd64) target=x86_64-unknown-linux-musl ;;
    *) echo "unsupported Docker architecture" >&2; exit 1 ;;
esac
rustup target list --installed | grep -qx "$target" || rustup target add "$target"
apps/build.sh
./scripts/base2histogram.sh
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
cargo zigbuild --profile local --locked -p innos-server -p innos-cli --target "$target"
web=target/server-ui
./scripts/web.sh web "$web"
docker build -q --target local --build-context bin="${CARGO_TARGET_DIR:-target}/$target/local" \
    --build-context ui="$web" \
    -f docker/Dockerfile -t "${INNOS_IMAGE:-innos-dev}" . >/dev/null
