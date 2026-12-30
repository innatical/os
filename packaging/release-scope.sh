#!/bin/sh
set -eu

cd "$(dirname "$0")/.."
case $# in
    1 | 2) ;;
    *) echo "usage: release-scope.sh <tag> [<commit>]" >&2; exit 1 ;;
esac
tag=$1
rev=${2:-$tag}
version=${tag#v}
claimed=
case "$version" in
    *+*) claimed=${version#*+} version=${version%%+*} ;;
esac
case "$version" in
    *-*) betas=true ;;
    *) betas=false ;;
esac
core=${version%%-*}
line=${core%.*}
patch=${core##*.}
contracts='crates/innos-desktop-protocol crates/innos-ui-client'

if [ "$patch" = 0 ]; then
    if [ -n "$claimed" ]; then
        echo "$tag starts the $line line, so it releases everything: drop the +$claimed" >&2
        exit 1
    fi
else
    base=$(git tag -l "v$line.0")
    if [ -z "$base" ] && [ "$betas" = true ]; then
        base=$(git tag -l "v$line.0-*" | sort -V | tail -n 1)
    fi
    if [ -z "$base" ]; then
        echo "$tag patches the $line line, but v$line.0 hasn't been released to start it" >&2
        exit 1
    fi
    # shellcheck disable=SC2086
    broken=$(git diff --name-only -I '^version = "' "$base" "$rev" -- $contracts)
    if [ -n "$broken" ]; then
        printf '%s changed since %s, so this needs a new line (just release without parts):\n%s\n' "$contracts" "$base" "$broken" >&2
        exit 1
    fi
fi

repo=${GITHUB_REPOSITORY:-innatical/os}

releases=$(gh api "repos/$repo/releases?per_page=100")

previous() {
    printf '%s' "$releases" | jq -r --arg tag "$tag" --arg prefix "$1" --arg signed "$2" --argjson betas "$betas" '
        .[] | select(.draft | not)
            | select(.tag_name != $tag)
            | select($betas or (.tag_name | split("+")[0] | contains("-") | not))
            | select(any(.assets[]; .name == $signed))
            | select(any(.assets[]; .name | startswith($prefix)))
            | .tag_name' |
        while read -r candidate; do
            main=${candidate#v}
            main=${main%%+*}
            newest=$(printf '%s\n%s\n' "$main" "$version" | sort -V | tail -n 1)
            [ "$newest" = "$main" ] || echo "$main $candidate"
        done |
        sort -V -k 1,1 | tail -n 1 | cut -d ' ' -f 2
}

previous_ui() {
    { curl -fs --retry 3 https://cdn.innatical.com/releases/os/desktop-ui/index.json || true; } | jq -r '(.releases | map(.version)) - (.revoked // []) | .[]' |
        while read -r released; do
            case "$released" in *-*) [ "$betas" = true ] || continue ;; esac
            [ "$(printf '%s\n%s\n' "$released" "$version" | sort -V | tail -n 1)" = "$released" ] && continue
            found=$(git tag -l "v$released" "v$released+*" | head -n 1)
            [ -z "$found" ] || echo "$released $found"
        done |
        sort -V -k 1,1 | tail -n 1 | cut -d ' ' -f 2
}

common='crates/innos-(core|sdk|seal)/|patches/base2histogram/|scripts/(base2histogram|patched)\.sh$|apps/|\.cargo/|Cargo\.toml$|rust-toolchain\.toml$|LICENSE$|install\.sh$|docker/Dockerfile$|packaging/|\.github/workflows/release\.yml$'
server_inputs="^($common|crates/innos-(server|cli|ui-client)/)"
desktop_inputs="^($common|crates/innos-(compositor|desktop|desktop-protocol|keyring|portal|diskd|unlock|look)/|docker/desktop/|image/|patches/smithay/|scripts/(r2|smithay)\.sh$)"
client_inputs='^(crates/innos-(cli|core|seal|ui-client)/|crates/innos-sdk/wit/|install\.sh$|\.cargo/|Cargo\.toml$|rust-toolchain\.toml$|LICENSE$|packaging/(release|sign-cli)\.sh$|\.github/workflows/release\.yml$)'
installer_inputs='^(crates/innos-(installer|ui|ui-client|desktop-protocol)/|packaging/keys/(release|backup)\.pub$|innship\.toml$|scripts/installer-|rust-toolchain\.toml$|\.github/workflows/installer\.yml$)'
ui_inputs='^(docs/manual/|crates/innos-(ui|ui-client|desktop-ui|server-ui|look|desktop-protocol)/|docker/native/|scripts/web|rust-toolchain\.toml$|\.github/workflows/desktop-ui\.yml$)'
elsewhere='^(docs/|e2e/|dev/|just/|justfile$|compose\.yaml$|[^/]*\.md$|docker/(build-local\.sh$|cluster\.sh$|start\.sh$)|scripts/|\.github/)'

unknown() {
    grep -Ev "$elsewhere" | grep -Ev "$server_inputs" | grep -Ev "$desktop_inputs" | grep -Ev "$installer_inputs" |
        grep -Ev "$ui_inputs" | grep -vx Cargo.lock || true
}

needed() {
    since=$1
    if [ -z "$since" ]; then
        echo true
        return
    fi
    files=$(git diff --name-only "$since" "$rev" -- . ':!*Cargo.toml' ':!*Cargo.lock'
        git diff --name-only -I '^version = "' "$since" "$rev" -- '*Cargo.toml' '*Cargo.lock')
    if [ -n "$(printf '%s\n' "$files" | grep -E "$2")" ] || [ -n "$(printf '%s\n' "$files" | unknown)" ]; then
        echo true
        return
    fi
    if [ -n "$3" ] && printf '%s\n' "$files" | grep -qx Cargo.lock; then
        lock=$(mktemp)
        git show "$since:Cargo.lock" > "$lock"
        if git show "$rev:Cargo.lock" | python3 -I packaging/lock-affects.py "$lock" /dev/stdin $3; then
            rm -f "$lock"
            echo true
            return
        fi
        rm -f "$lock"
    fi
    echo false
}

server=$(needed "$(previous innos-server-linux- innos-server-manifest.json)" "$server_inputs" "innos-server innos-cli")
desktop=$(needed "$(previous innos-desktop- innos-desktop-manifest.json)" "$desktop_inputs" "innos-desktop innos-keyring innos-portal innos-diskd innos-unlock")
installer=$(needed "$(previous innos-installer- innos-installer-manifest.json)" "$installer_inputs" "")
ui=$(needed "$(previous_ui)" "$ui_inputs" "")

changed=
for target in server desktop installer ui; do
    eval "[ \"\$$target\" = false ] || changed=\"\$changed.$target\""
done
changed=${changed#.}
if [ "$patch" = 0 ] || [ "$changed" = server.desktop.installer.ui ]; then
    echo "suggest=$version"
elif [ -n "$changed" ]; then
    echo "suggest=$version+$changed"
fi

if [ -n "$claimed" ]; then
    for target in $(printf '%s' "$claimed" | tr . ' '); do
        case "$target" in
            server | desktop | installer | ui) ;;
            *) echo "$tag names $target, but releases are for server, desktop, installer or ui" >&2; exit 1 ;;
        esac
    done
    for target in server desktop installer ui; do
        claims=false
        case ".$claimed." in *".$target."*) claims=true ;; esac
        eval "needs=\$$target"
        if [ "$needs" = true ] && [ "$claims" = false ] && [ "$betas" = true ]; then
            echo "$target changed since its last release, and $tag leaves it for a later one" >&2
        elif [ "$needs" = true ] && [ "$claims" = false ]; then
            echo "$target changed since its last release, so $tag has to include it (or drop the +)" >&2
            exit 1
        fi
        eval "$target=$claims"
    done
else
    server=true desktop=true installer=true ui=true
fi

client=false
if [ "$server" = true ]; then
    client=$(needed "$(previous innos-cli-macos- innos-cli-SHA256SUMS)" "$client_inputs" "innos-cli")
fi

echo "server=$server"
echo "desktop=$desktop"
echo "client=$client"
echo "installer=$installer"
echo "ui=$ui"
[ "$server" = false ] || [ "$client" = true ] || echo "client_from=$(previous innos-cli-macos- innos-cli-SHA256SUMS)"
