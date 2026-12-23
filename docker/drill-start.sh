#!/bin/sh
set -eu

if [ -n "${DRILL_DISK:-}" ]; then
    image=/var/lib/docker/drill-volumes.img
    mkdir -p /var/lib/docker/volumes
    if [ ! -f "$image" ]; then
        truncate -s "$DRILL_DISK" "$image"
        mkfs.ext4 -q -m 0 "$image"
    fi
    mountpoint -q /var/lib/docker/volumes || mount -o loop "$image" /var/lib/docker/volumes
fi
exec start
