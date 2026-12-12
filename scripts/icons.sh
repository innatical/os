#!/bin/sh
# Writes crates/innos-ui/src/fa_icons.rs from the names in crates/innos-ui/fa.txt. Font Awesome Pro can't be
# published, so it's only used when FONTAWESOME_PACKAGE_TOKEN is set; otherwise Font Awesome Free.
set -eu
cd "$(dirname "$0")/.."
version=7.3.1
if [ -n "${FONTAWESOME_PACKAGE_TOKEN:-}" ]; then package=pro-solid-svg-icons; else package=free-solid-svg-icons; fi
stamp="$package $version $(cksum < crates/innos-ui/fa.txt) $(cksum < scripts/icons.mjs)"
if [ -f crates/innos-ui/src/fa_icons.rs ] && [ "$(cat .icons/stamp 2>/dev/null)" = "$stamp" ]; then
    exit 0
fi
mkdir -p .icons
installed=$(sed -n 's/^ *"version": "\(.*\)",*$/\1/p' ".icons/node_modules/@fortawesome/$package/package.json" 2>/dev/null | head -n 1)
if [ "$installed" != "$version" ]; then
    printf '{ "private": true }\n' > .icons/package.json
    if [ "$package" = pro-solid-svg-icons ]; then
        printf '@fortawesome:registry=https://npm.fontawesome.com/\n//npm.fontawesome.com/:_authToken=${FONTAWESOME_PACKAGE_TOKEN}\n' > .icons/.npmrc
    else
        rm -f .icons/.npmrc
    fi
    (cd .icons && npm install --silent --no-save --no-package-lock --ignore-scripts "@fortawesome/$package@$version")
fi
node scripts/icons.mjs "$PWD/.icons/node_modules/@fortawesome/$package" crates/innos-ui/src/fa_icons.rs crates/innos-ui/fa.txt
echo "$stamp" > .icons/stamp
echo "Wrote crates/innos-ui/src/fa_icons.rs from Font Awesome ${package%%-*}"
