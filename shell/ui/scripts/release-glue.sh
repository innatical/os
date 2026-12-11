#!/bin/sh
# Appends release() to the wasm-bindgen glue so a page that goes away stops holding the wasm instance.
set -eu
glue=$1
grep -q '^let wasmModule, wasmInstance, wasm;$' "$glue" || { echo "release-glue: unexpected wasm-bindgen glue in $glue" >&2; exit 1; }
{
    printf '\nexport function release() {\n    wasm = undefined;\n    wasmInstance = undefined;\n    wasmModule = undefined;\n'
    sed -n 's/^let \(cached[A-Za-z0-9]*Memory0\) = null;$/    \1 = null;/p' "$glue"
    printf '}\n'
} >> "$glue"
