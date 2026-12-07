#!/bin/sh
set -eu

cd "$(dirname "$0")/.."
rm -rf builtin
for app in apps/*/; do
    id=$(sed -n 's/^id = "\(.*\)"$/\1/p' "$app/innapp.toml")
    name=$(sed -n 's/^name = "\(.*\)"$/\1/p' "$app/Cargo.toml" | head -n 1)
    target=${CARGO_TARGET_DIR:-$app/target}
    cargo build --release --locked --target wasm32-wasip2 --manifest-path "$app/Cargo.toml"
    mkdir -p "builtin/$id"
    cp "$app/innapp.toml" "builtin/$id/"
    cp "$target/wasm32-wasip2/release/$name.wasm" "builtin/$id/app.wasm"
    icon=$(sed -n 's/^icon = "\(.*\)"$/\1/p' "$app/innapp.toml")
    [ -z "$icon" ] || cp "$app/$icon" "builtin/$id/"
done
