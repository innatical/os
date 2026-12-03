#!/bin/sh
set -eu

rm -f /var/run/docker.pid
dockerd-entrypoint.sh dockerd --host=unix:///var/run/docker.sock --log-level=warn &
until docker info >/dev/null 2>&1; do
    kill -0 $! || exit 1
    sleep 0.5
done

exec innos
