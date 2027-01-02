#!/bin/sh
set -eu

cd "$(dirname "$0")/.."
nvidia=https://developer.download.nvidia.com/compute/cuda/repos/debian13/x86_64
mac=https://bananas-archive.debian.net/bananas-archive/dists/unstable-bananas/main/binary-arm64
work=$(mktemp -d)

snapshot=${1:-}
if [ -z "$snapshot" ] || [ "$snapshot" = newest ]; then
    days=7
    [ "$snapshot" != newest ] || days=0
    since=$(jq -nr --argjson days "$days" 'now - ($days + 7) * 86400 | strftime("%Y%m%dT%H%M%SZ")')
    until=$(jq -nr --argjson days "$days" 'now - $days * 86400 | strftime("%Y%m%dT%H%M%SZ")')
    snapshot=$(curl -fsS --retry 3 "https://snapshot.debian.org/mr/timestamp/?archive=debian&after=$since" |
        jq -er --arg until "$until" --arg current "$(cat image/base/snapshot)" '[.result.debian[] | select(. <= $until)] | max // error("there are no snapshots from that week") | [., $current] | max')
fi
printf '%s\n' "$snapshot" | grep -qxE '[0-9]{8}T[0-9]{6}Z' || { echo "a snapshot looks like 20261225T143819Z, not $snapshot" >&2; exit 1; }
curl -fsSL --retry 3 -o /dev/null "https://snapshot.debian.org/archive/debian/$snapshot/dists/sid/InRelease" || { echo "there's no snapshot $snapshot" >&2; exit 1; }
# A container newer than the snapshot has packages apt can't match.
tag=$(curl -fsS --retry 3 "https://hub.docker.com/v2/repositories/library/debian/tags?name=sid-2&page_size=100" |
    jq -er --arg day "${snapshot%T*}" '[.results[].name | select(test("^sid-[0-9]{8}$") and .[4:] < $day)] | max // error("there is no debian:sid image from before the snapshot")')
digest=$(docker buildx imagetools inspect "debian:$tag" --format '{{.Manifest.Digest}}')
printf '%s\n' "$digest" | grep -qxE 'sha256:[0-9a-f]{64}' || { echo "couldn't read debian:$tag's digest" >&2; exit 1; }

curl -fsSL --retry 3 -o "$work/nvidia.gz" "$nvidia/Packages.gz"
gzip -dc "$work/nvidia.gz" | awk '/^Package: / { name = $2 } /^Version: / { print name, $2 }' > "$work/nvidia"
while read -r package _; do
    version=$(awk -v name="$package" '$1 == name { print $2 }' "$work/nvidia" | sort -V | tail -n 1)
    [ -n "$version" ] || { echo "NVIDIA's repository has no $package" >&2; exit 1; }
    echo "$package $version"
done < image/base/nvidia/versions > "$work/versions"

curl -fsSL --retry 3 -o "$work/mac.gz" "$mac/Packages.gz"
gzip -dc "$work/mac.gz" | awk '/^Package: / { name = $2 } /^Depends: / && name == "linux-image-asahi"' |
    sed -nE 's/.*linux-image-([0-9][^ ]*-asahi) \(= ([^)]+)\).*/\1 \2/p' > "$work/kernel"
[ "$(wc -l < "$work/kernel" | tr -d ' ')" = 1 ] || { echo "couldn't tell which Mac kernel is newest" >&2; exit 1; }

printf '%s\n' "$snapshot" > image/base/snapshot
cat "$work/versions" > image/base/nvidia/versions
cat "$work/kernel" > image/base/mac/kernel
for file in image/Dockerfile docker/desktop/Dockerfile docker/native/Dockerfile; do
    SNAPSHOT=$snapshot DIGEST=$digest perl -pi -e 's/^(FROM debian:sid)@\S+/$1\@$ENV{DIGEST}/; s/^(ARG SNAPSHOT)=\S+/$1=$ENV{SNAPSHOT}/' "$file"
done
echo "Debian sid as of $snapshot"
echo "NVIDIA's driver $(awk '$1 == "nvidia-open" { print $2 }' image/base/nvidia/versions)"
echo "Mac kernel $(cut -d' ' -f1 image/base/mac/kernel)"
