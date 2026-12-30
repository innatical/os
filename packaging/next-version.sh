#!/bin/sh
# Prints the next release tag for <rev> (HEAD by default). A new week starts a new line with a full release, and
# releases in the same week are patches. Naming parts makes a patch of only those parts on the newest line.
#   next-version.sh [--beta] [--rev <rev>] [server] [desktop] [installer] [ui]
set -eu

cd "$(dirname "$0")/.."
beta=false rev=HEAD parts=
while [ $# -gt 0 ]; do
    case "$1" in
        --beta) beta=true ;;
        --rev) rev=$2; shift ;;
        server | desktop | installer | ui) parts="$parts $1" ;;
        *) echo "usage: next-version.sh [--beta] [--rev <rev>] [server] [desktop] [installer] [ui]" >&2; exit 1 ;;
    esac
    shift
done

versions=$(git tag -l 'v*' | sed -e 's/^v//' -e 's/+.*//' | grep -E '^[0-9]+\.[0-9]+\.[0-9]+(-|$)' || true)
line=$(printf '%s\n' "$versions" | sed -n 's/^\([0-9]*\.[0-9]*\)\..*/\1/p' | sort -t . -k 1,1n -k 2,2n -u | tail -n 1)
escape() { printf '%s' "$1" | sed 's/\./\\./g'; }
released() { printf '%s\n' "$versions" | grep -qx "$(escape "$1")"; }
broken() { [ -n "$(git diff --name-only -I '^version = "' "v$line.0" "$rev" -- crates/innos-desktop-protocol crates/innos-ui-client)" ]; }

year=$(date -u +%g | sed 's/^0*//')
week=$(date -u +%V | sed 's/^0*//')
newer_week() {
    [ -z "$line" ] || [ "$year" -gt "${line%.*}" ] || { [ "$year" = "${line%.*}" ] && [ "$week" -gt "${line#*.}" ]; }
}

if [ -n "$parts" ]; then
    [ -n "$line" ] && { released "$line.0" || { [ "$beta" = true ] && printf '%s\n' "$versions" | grep -q "^$(escape "$line.0")-"; }; } || { echo "only a released line can be patched, and $line.0 isn't out yet" >&2; exit 1; }
    last=$(printf '%s\n' "$versions" | sed -n "s/^$(escape "$line")\.\([0-9]*\)$/\1/p" | sort -n | tail -n 1)
    next=$line.$((last + 1))
elif newer_week; then
    next=$year.$week.0
elif ! released "$line.0"; then
    next=$line.0
elif broken; then
    year=${line%.*} week=$((${line#*.} + 1))
    [ "$week" -le 53 ] || year=$((year + 1)) week=1
    next=$year.$week.0
else
    last=$(printf '%s\n' "$versions" | sed -n "s/^$(escape "$line")\.\([0-9]*\)$/\1/p" | sort -n | tail -n 1)
    next=$line.$((last + 1))
fi

if [ "$beta" = true ]; then
    # A beta can lose its tag and still be published, and then its version can't be used again
    published=$(curl -fsS --fail-early --retry 3 "https://cdn.innatical.com/releases/os/{server,desktop,installer,desktop-ui,server-ui}/index.json")
    published=$(printf '%s' "$published" | jq -r '.releases[].version')
    n=$(printf '%s\n%s\n' "$versions" "$published" | sed -n "s/^$(escape "$next")-beta\.\([0-9]*\)$/\1/p" | sort -n | tail -n 1)
    next="$next-beta.$((${n:-0} + 1))"
fi

suffix=
for part in server desktop installer ui; do
    case " $parts " in *" $part "*) suffix="$suffix.$part" ;; esac
done
[ -z "$suffix" ] || next="$next+${suffix#.}"
echo "v$next"
