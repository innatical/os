#!/bin/sh
set -eu

saved=/var/lib/innos-accounts
for file in passwd shadow group gshadow; do
    [ -s "$saved/$file" ] && cp -p "$saved/$file" "/etc/$file"
done
(while sleep 2; do
    for file in passwd shadow group gshadow; do
        [ -f "/etc/$file" ] && ! cmp -s "/etc/$file" "$saved/$file" && cp -p "/etc/$file" "$saved/$file"
    done
done) &

innos hold /var/lib/innos || true
rm -f /var/run/docker.pid
dockerd-entrypoint.sh dockerd --host=unix:///var/run/docker.sock --log-level=warn \
    --bip=10.200.0.1/24 --default-address-pool base=10.201.0.0/16,size=24 &
until docker info >/dev/null 2>&1; do
    kill -0 $! || exit 1
    sleep 0.5
done

exec innos
