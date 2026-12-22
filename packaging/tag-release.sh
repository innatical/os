#!/bin/sh
# Pulls main, works out the next release tag (see next-version.sh), checks it, and pushes it to start the release.
#   tag-release.sh [--beta] [server] [desktop] [installer] [ui]
set -eu

cd "$(dirname "$0")/.."
git fetch -q --tags origin main
if [ "$(git rev-parse --abbrev-ref HEAD)" = main ]; then
    git merge -q --ff-only origin/main || { echo "main has commits origin doesn't, so push them first" >&2; exit 1; }
fi
rev=$(git rev-parse origin/main)

tag=$(packaging/next-version.sh --rev "$rev" "$@")
packaging/release-scope.sh "$tag" "$rev" >/dev/null

echo "Release $tag from $(git log -1 --format='%h %s' "$rev")"
printf 'Push it? [y/N] '
read -r answer
case "$answer" in
    y | Y | yes) ;;
    *) echo "Not released"; exit 1 ;;
esac
git tag -a "$tag" -m "$tag" "$rev"
git push -q origin "refs/tags/$tag"
echo "Pushed $tag: https://github.com/${GITHUB_REPOSITORY:-innatical/os}/actions/workflows/release.yml"
