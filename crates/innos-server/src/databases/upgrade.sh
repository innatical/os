set -eu
from=$1; to=$2
root=/var/lib/postgresql; old=$root/$from/docker; new=$root/$to/docker; bin=/usr/lib/postgresql

if [ "$(cat "$old/PG_VERSION")" != "$from" ]; then
    echo "there's no Postgres $from database to upgrade" >&2
    exit 1
fi
need=$(du -sk "$old" | cut -f1)
free=$(df -Pk "$root" | awk 'NR == 2 { print $4 }')
if [ "$free" -lt $((need + need / 10 + 1048576)) ]; then
    echo "there isn't enough free space for a second copy of the database, which the upgrade needs" >&2
    exit 1
fi

rm -rf "${root:?}/$to"
mkdir -p "$new"
chown postgres:postgres "$root/$to" "$new"
work=$(mktemp -d)
chown postgres:postgres "$work"
cd "$work"

sums=$("$bin/$from/bin/pg_controldata" "$old" | sed -n 's/^Data page checksum version: *//p')
if [ "$sums" = 0 ]; then sums=--no-data-checksums; else sums=--data-checksums; fi
gosu postgres initdb -U app "$sums" -D "$new" >init 2>&1 || { cat init >&2; exit 1; }

upgrade() {
    gosu postgres pg_upgrade -U app -b "$bin/$from/bin" -B "$bin/$to/bin" -d "$old" -D "$new" -j "$(nproc)" "$@" >said 2>&1 && return
    tail -n 30 said >&2
    find "$new/pg_upgrade_output.d" -name '*.txt' -exec tail -n 30 {} + >&2 2>/dev/null
    exit 1
}
upgrade --check
upgrade
cp -p "$old/pg_hba.conf" "$new/pg_hba.conf"

gosu postgres pg_ctl -D "$new" -s -w -t 900 -l "$work/log" -o "-c listen_addresses='' -c unix_socket_directories=$work" start || { tail -n 30 log >&2; exit 1; }
gosu postgres vacuumdb -h "$work" -U app --all --analyze-in-stages --missing-stats-only -q
gosu postgres pg_ctl -D "$new" -s -m fast -w stop

# The old change log can't be replayed on the new version, and would hide how far back a restore can go.
if [ -d "$root/archive" ]; then
    rm -rf "${old:?}/archive"
    mv "$root/archive" "$old/archive"
fi
touch "$root/$from"
sync
