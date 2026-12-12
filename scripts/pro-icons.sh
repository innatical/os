#!/bin/sh
# Font Awesome Pro can't be public, so CI caches the generated icons in R2 behind the secrets instead of the Actions cache, which forks can read.
set -eu
cd "$(dirname "$0")/.."
: "${FONTAWESOME_PACKAGE_TOKEN:?is not set}"
hash=$(cat crates/innos-ui/fa.txt scripts/icons.mjs scripts/icons.sh | sha256sum | cut -c1-32)
object="innos-ci/cache/fontawesome/$hash.rs"
icons=crates/innos-ui/src/fa_icons.rs
if sh scripts/r2.sh get "$object" "$icons" 2>/dev/null; then
    echo "Pro icons from the cache"
else
    sh scripts/icons.sh
    sh scripts/r2.sh put "$object" "$icons" text/plain
fi
