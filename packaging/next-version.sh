#!/bin/sh
set -eu

cd "$(dirname "$0")/.."
case "${1:-}" in
    "" | beta) ;;
    *) echo "usage: next-version.sh [beta]" >&2; exit 1 ;;
esac

week="$(date -u +%g | sed 's/^0*//').$(date -u +%V | sed 's/^0//')"
pattern=$(printf '%s' "$week" | sed 's/\./\\./g')
tags=$(git ls-remote --tags --refs origin "refs/tags/v$week.*" | sed -e 's|.*refs/tags/v||' -e 's/+.*//')

last=$(printf '%s\n' "$tags" | sed -n "s/^$pattern\.\([0-9]*\)$/\1/p" | sort -n | tail -n 1)
next="$week.$((${last:--1} + 1))"
if [ "${1:-}" = beta ]; then
    beta=$(printf '%s\n' "$tags" | sed -n "s/^$(printf '%s' "$next" | sed 's/\./\\./g')-beta\.\([0-9]*\)$/\1/p" | sort -n | tail -n 1)
    next="$next-beta.$((${beta:-0} + 1))"
fi
scope=$(packaging/release-scope.sh "v$next" HEAD 2>/dev/null) || {
    echo "couldn't work out what changed (is gh signed in?), so this is for everything" >&2
    echo "$next"
    exit 0
}
suggest=$(printf '%s\n' "$scope" | sed -n 's/^suggest=//p')
[ -n "$suggest" ] || { echo "nothing changed since the last release" >&2; exit 1; }
echo "$suggest"
