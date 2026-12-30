#!/bin/sh
# Takes back a release: stops its run, then deletes the GitHub release and the tag. Parts of a pre-release that are
# already published are revoked and deleted from the CDN first. A published full release can only be revoked.
#   unrelease.sh <tag>
set -eu

cd "$(dirname "$0")/.."
[ $# = 1 ] || { echo "usage: unrelease.sh <tag>" >&2; exit 2; }
tag=$1
printf '%s\n' "$tag" | grep -qxE 'v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?(\+[a-z.-]+)?' || { echo "$tag isn't a release tag" >&2; exit 2; }
version=${tag#v}
version=${version%%+*}
repo=${GITHUB_REPOSITORY:-innatical/os}

find_published() {
    published=
    for project in server desktop installer desktop-ui server-ui; do
        # The query skips the CDN's cache, which can hold an old answer
        code=$(curl -sS --retry 3 -o /dev/null -w '%{http_code}' \
            "https://cdn.innatical.com/releases/os/$project/$version/manifest.json?$(date +%s)-$$") || code=failed
        case "$code" in
            404) ;;
            200) published="$published $project" ;;
            *) echo "Couldn't check whether $project $version is published ($code), so stopped here" >&2; exit 1 ;;
        esac
    done
    published=${published# }
}

refuse_full_release() {
    [ -n "$published" ] || return 0
    case "$version" in *-*) return 0 ;; esac
    echo "$version is a full release and already published, so it can only be revoked:" >&2
    echo "  just revoke $version $published" >&2
    exit 1
}

active_runs() {
    gh run list --repo "$repo" --workflow release.yml --branch "$tag" --json databaseId,status \
        --jq '.[] | select(.status != "completed") | .databaseId'
}

find_published
refuse_full_release
remote=$(git ls-remote origin "refs/tags/$tag")
releases=$(gh api --paginate "repos/$repo/releases?per_page=100" --jq '.[].tag_name')
release=$(printf '%s\n' "$releases" | grep -Fx -- "$tag" || true)
runs=$(active_runs)
if [ -z "$remote$release$runs$published" ] && ! git rev-parse -q --verify "refs/tags/$tag" >/dev/null; then
    echo "There's no $tag to take back" >&2
    exit 1
fi

[ -z "$published" ] || echo "Already published, so these will be revoked and deleted from the CDN: $published"
printf 'Stop %s and delete its GitHub release and tag? [y/N] ' "$tag"
read -r answer
case "$answer" in
    y | Y | yes) ;;
    *) echo "Not deleted"; exit 1 ;;
esac

for run in $runs; do
    gh run cancel "$run" --repo "$repo"
done
tries=0
while runs=$(active_runs) && [ -n "$runs" ]; do
    tries=$((tries + 1))
    [ "$tries" -le 60 ] || { echo "The run hasn't stopped after 5 minutes, so nothing was deleted" >&2; exit 1; }
    sleep 5
done
[ -z "$runs" ] || exit 1

find_published
refuse_full_release
if [ -n "$published" ]; then
    gh workflow run revoke.yml --repo "$repo" --ref main -f version="$version" -f projects="$published" -f delete=true
    echo "Waiting for https://github.com/$repo/actions/workflows/revoke.yml"
    tries=0
    while find_published && [ -n "$published" ]; do
        tries=$((tries + 1))
        [ "$tries" -le 60 ] || { echo "Still on the CDN after 5 minutes: $published. The GitHub release and tag were kept" >&2; exit 1; }
        sleep 5
    done
fi

[ -z "$release" ] || gh release delete "$tag" --repo "$repo" --yes
[ -z "$remote" ] || git push -q origin --delete "refs/tags/$tag"
if git rev-parse -q --verify "refs/tags/$tag" >/dev/null; then
    git tag -d "$tag" >/dev/null
fi
echo "Took back $tag"
