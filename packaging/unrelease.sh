#!/bin/sh
# Takes back a release tag that hasn't published anything: stops its run, then deletes the GitHub release and the tag.
#   unrelease.sh <tag>
set -eu

cd "$(dirname "$0")/.."
[ $# = 1 ] || { echo "usage: unrelease.sh <tag>" >&2; exit 2; }
tag=$1
printf '%s\n' "$tag" | grep -qxE 'v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?(\+[a-z.]+)?' || { echo "$tag isn't a release tag" >&2; exit 2; }
version=${tag#v}
version=${version%%+*}
repo=${GITHUB_REPOSITORY:-innatical/os}

check_unpublished() {
    published=
    for project in server desktop installer desktop-ui server-ui; do
        # The query skips the CDN's cache, which can hold an old 404
        code=$(curl -sS --retry 3 -o /dev/null -w '%{http_code}' \
            "https://cdn.innatical.com/releases/os/$project/$version/manifest.json?$(date +%s)-$$") || code=failed
        case "$code" in
            404) ;;
            200) published="$published $project" ;;
            *) echo "Couldn't check whether $project $version is published ($code), so nothing was deleted" >&2; exit 1 ;;
        esac
    done
    [ -n "$published" ] || return 0
    echo "$version is already published, so its tag has to stay. Revoke it and release a new version instead:" >&2
    echo "  just revoke $version$published" >&2
    exit 1
}

active_runs() {
    gh run list --repo "$repo" --workflow release.yml --branch "$tag" --json databaseId,status \
        --jq '.[] | select(.status != "completed") | .databaseId'
}

check_unpublished
remote=$(git ls-remote origin "refs/tags/$tag")
releases=$(gh api --paginate "repos/$repo/releases?per_page=100" --jq '.[].tag_name')
release=$(printf '%s\n' "$releases" | grep -Fx -- "$tag" || true)
runs=$(active_runs)
if [ -z "$remote$release$runs" ] && ! git rev-parse -q --verify "refs/tags/$tag" >/dev/null; then
    echo "There's no $tag to take back" >&2
    exit 1
fi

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
check_unpublished

[ -z "$release" ] || gh release delete "$tag" --repo "$repo" --yes
[ -z "$remote" ] || git push -q origin --delete "refs/tags/$tag"
if git rev-parse -q --verify "refs/tags/$tag" >/dev/null; then
    git tag -d "$tag" >/dev/null
fi
echo "Took back $tag"
