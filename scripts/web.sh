#!/bin/sh
# Builds the web desktop into crates/innos-server-ui/dist. With an output folder, also copies the files that ship there.
# Needs .gpui and the icons in place first: scripts/gpui.sh and scripts/icons.sh.
set -eu
cd "$(dirname "$0")/.."
profile=${1:-web}
out=${2:-}

version=$(sed -n '/^name = "wasm-bindgen"$/{n;s/^version = "\(.*\)"$/\1/p;}' crates/innos-ui/Cargo.lock)
[ -n "$version" ] || { echo "Cargo.lock doesn't pin wasm-bindgen" >&2; exit 1; }
bindgen=wasm-bindgen
if ! wasm-bindgen --version 2>/dev/null | grep -q " $version$"; then
    bindgen=$PWD/target/tools/wasm-bindgen-$version/wasm-bindgen
    if [ ! -x "$bindgen" ]; then
        case "$(uname -s)-$(uname -m)" in
            Linux-x86_64) platform=x86_64-unknown-linux-musl ;;
            Linux-aarch64) platform=aarch64-unknown-linux-musl ;;
            Darwin-arm64) platform=aarch64-apple-darwin ;;
            Darwin-x86_64) platform=x86_64-apple-darwin ;;
            *) echo "no prebuilt wasm-bindgen for $(uname -s) $(uname -m)" >&2; exit 1 ;;
        esac
        mkdir -p "$(dirname "$bindgen")"
        curl -fsSL --proto '=https' "https://github.com/wasm-bindgen/wasm-bindgen/releases/download/$version/wasm-bindgen-$version-$platform.tar.gz" |
            tar -xz -C "$(dirname "$bindgen")" --strip-components=1
    fi
fi

cargo build --locked --manifest-path crates/innos-ui/Cargo.toml -p innos-server-ui --target wasm32-unknown-unknown --profile "$profile"
dist=crates/innos-server-ui/dist
"$bindgen" --target web --out-dir "$dist" --out-name innos-server-ui "crates/innos-ui/target/wasm32-unknown-unknown/$profile/innos-server-ui.wasm"
./scripts/release-glue.sh "$dist/innos-server-ui.js"
cp crates/innos-server-ui/index.html crates/innos-server-ui/boot.js "$dist/"

if [ -n "$out" ]; then
    rm -rf "$out"
    mkdir -p "$out"
    cp "$dist/boot.js" "$dist/innos-server-ui.js" "$dist/innos-server-ui_bg.wasm" "$out/"
fi
echo "Built the web desktop into ${out:-$dist}"
