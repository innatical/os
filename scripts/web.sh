#!/bin/sh
# Builds the web desktop into crates/innos-server-ui/dist. With an output folder, also copies the files that ship there.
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

case "$(zig version 2>/dev/null)" in
    0.17.*) ;;
    *) echo "the Terminal app's libghostty-vt needs Zig 0.17 on PATH (https://ziglang.org/download/)" >&2; exit 1 ;;
esac

# Threads need std rebuilt with atomics, which only nightly can do; this is the nightly gpui's web examples pin.
nightly=nightly-2026-11-30
rustup run "$nightly" rustc --version >/dev/null 2>&1 && rustup component list --toolchain "$nightly" --installed | grep -q '^rust-src' ||
    rustup toolchain install "$nightly" --profile minimal --component rust-src --target wasm32-unknown-unknown
target=crates/innos-ui/target/threads
# libghostty-vt's build refuses release tags that aren't its own, so git mustn't find this repository from there.
export GIT_CEILING_DIRECTORIES="$PWD/crates/innos-ui/target"
# libghostty-vt is Zig; it must match the shared-memory features to link into the threaded module.
LIBGHOSTTY_VT_SYS_CPU=generic+atomics+bulk_memory+mutable_globals \
CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS="-C target-feature=+atomics,+bulk-memory,+mutable-globals -C link-arg=--shared-memory -C link-arg=--max-memory=4294967296 -C link-arg=--import-memory -C link-arg=--export=__wasm_init_tls -C link-arg=--export=__tls_size -C link-arg=--export=__tls_align -C link-arg=--export=__tls_base" \
    cargo "+$nightly" build --locked --manifest-path crates/innos-ui/Cargo.toml -p innos-server-ui --target wasm32-unknown-unknown --profile "$profile" --features threads --target-dir "$target" -Z build-std=std,panic_abort
dist=crates/innos-server-ui/dist
names=
[ "$profile" = web ] && names=--remove-name-section
"$bindgen" --target web $names --out-dir "$dist" --out-name innos-server-ui "$target/wasm32-unknown-unknown/$profile/innos-server-ui.wasm"
./scripts/release-glue.sh "$dist/innos-server-ui.js"
cp crates/innos-server-ui/index.html crates/innos-server-ui/boot.js "$dist/"

if [ -n "$out" ]; then
    rm -rf "$out"
    mkdir -p "$out"
    cp "$dist/boot.js" "$dist/innos-server-ui.js" "$dist/innos-server-ui_bg.wasm" "$out/"
fi
echo "Built the web desktop into ${out:-$dist}"
