#!/bin/sh
set -eu

cd "$(dirname "$0")/.."
case "$(docker info --format '{{.Architecture}}')" in
    aarch64 | arm64) target=aarch64-unknown-linux-musl ;;
    x86_64 | amd64) target=x86_64-unknown-linux-musl ;;
    *) echo "unsupported Docker architecture" >&2; exit 1 ;;
esac
rustup target list --installed | grep -qx "$target" || rustup target add "$target"
(cd web && bun install --frozen-lockfile && bun run build)
apps/build.sh
cargo zigbuild --profile local --locked -p innos-core --target "$target"
docker build -q --target local --build-context bin="${CARGO_TARGET_DIR:-target}/$target/local" \
    -f docker/Dockerfile -t innos-dev . >/dev/null
