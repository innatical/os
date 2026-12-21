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

common='crates/innos-(core|sdk)/|apps/|\.cargo/|Cargo\.toml$|rust-toolchain\.toml$|LICENSE$|install\.sh$|docker/Dockerfile$|packaging/|\.github/workflows/release\.yml$'
server_inputs="^($common|crates/innos-(server|cli)/)"
desktop_inputs="^($common|crates/innos-(compositor|desktop|desktop-protocol|keyring|portal|diskd)/|docker/desktop/|image/|patches/smithay\.patch$|scripts/(r2|smithay)\.sh$)"
client_inputs='^(crates/innos-(cli|core)/|\.cargo/|Cargo\.toml$|rust-toolchain\.toml$|LICENSE$|packaging/release\.sh$|\.github/workflows/release\.yml$)'
installer_inputs='^(crates/innos-(installer|ui|ui-client|desktop-protocol)/|crates/innos-core/src/os\.pub$|patches/gpui\.patch$|scripts/(gpui|icons|installer-)|rust-toolchain\.toml$|packaging/sign/|\.github/workflows/installer\.yml$)'
elsewhere='^(docs/|dev/|just/|justfile$|compose\.yaml$|[^/]*\.md$|crates/innos-(ui|ui-client|desktop-ui|server-ui)/|docker/(native/|build-local\.sh$|cluster\.sh$|start\.sh$)|scripts/|\.github/)'

unknown() {
    grep -Ev "$elsewhere" | grep -Ev "$server_inputs" | grep -Ev "$desktop_inputs" | grep -Ev "$installer_inputs" | grep -vx Cargo.lock || true
}

needed() {
    since=$(previous "$1" "$2")
    if [ -z "$since" ]; then
        echo true
        return
    fi
    files=$(git diff --name-only "$since" "$rev")
    if [ -n "$(printf '%s\n' "$files" | grep -E "$3")" ] || [ -n "$(printf '%s\n' "$files" | unknown)" ]; then
        echo true
        return
    fi
    if [ -n "$4" ] && printf '%s\n' "$files" | grep -qx Cargo.lock; then
        lock=$(mktemp)
        git show "$since:Cargo.lock" > "$lock"
        if git show "$rev:Cargo.lock" | python3 -I packaging/lock-affects.py "$lock" /dev/stdin $4; then
            rm -f "$lock"
            echo true
            return
        fi
        rm -f "$lock"
    fi
    echo false
}

server=$(needed innos-server-linux- install.sh.sig "$server_inputs" "innos-server innos-cli")
desktop=$(needed innos-desktop-linux- install.sh.sig "$desktop_inputs" "innos-desktop innos-keyring innos-portal innos-diskd")
installer=$(needed innos-installer.json innos-installer.json.sig "$installer_inputs" "")

changed=
for target in server desktop installer; do
    eval "[ \"\$$target\" = false ] || changed=\"\$changed.$target\""
done
changed=${changed#.}
if [ "$changed" = server.desktop.installer ]; then
    echo "suggest=$version"
elif [ -n "$changed" ]; then
    echo "suggest=$version+$changed"
fi

if [ -n "$claimed" ]; then
    for target in $(printf '%s' "$claimed" | tr . ' '); do
        case "$target" in
            server | desktop | installer) ;;
            *) echo "$tag names $target, but releases are for server, desktop or installer" >&2; exit 1 ;;
        esac
    done
    for target in server desktop installer; do
        claims=false
        case ".$claimed." in *".$target."*) claims=true ;; esac
        eval "needs=\$$target"
        if [ "$needs" = true ] && [ "$claims" = false ]; then
            echo "$target changed since its last release, so $tag has to include it (or drop the +)" >&2
            exit 1
        fi
        eval "$target=$claims"
    done
else
    server=true desktop=true installer=true
fi

client=false
if [ "$server" = true ]; then
    client=$(needed innos-macos- install.sh.sig "$client_inputs" "innos-cli")
fi

echo "server=$server"
echo "desktop=$desktop"
echo "client=$client"
echo "installer=$installer"
[ "$server" = false ] || [ "$client" = true ] || echo "client_from=$(previous innos-macos- install.sh.sig)"
