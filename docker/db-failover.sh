#!/usr/bin/env bash
set -uo pipefail

# Runs failover drills against a cluster from docker/cluster.sh that has a
# deployed `[databases.main]` Postgres with `copies = 2`.

project=${INNOS_CLUSTER_PROJECT:-innos-cluster}
network=${project}_default
failed=0

srv() { echo "$project-server-$1-1"; }
now() { perl -MTime::HiRes=time -e 'printf "%.1f", time'; }
say() { printf '%s  %s\n' "$(date +%H:%M:%S)" "$*"; }
pass() { say "PASS $*"; }
fail() { say "FAIL $*"; failed=1; }

db() { docker exec "$(srv "$1")" docker ps --filter label=innos.database --format '{{.Names}}' 2>/dev/null | head -1; }

q() {
    local c
    c=$(db "$1")
    [ -n "$c" ] || return 1
    timeout 5 docker exec "$(srv "$1")" docker exec "$c" \
        psql -U app -d app -h /var/run/postgresql -AtX -v ON_ERROR_STOP=1 -c "$2" 2>&1
}

writable() { [ "$(q "$1" "select not pg_is_in_recovery() and current_setting('default_transaction_read_only') = 'off'")" = t ]; }
streaming() { [ "$(q "$1" "select coalesce((select status from pg_stat_wal_receiver), '')")" = streaming ]; }

servers() { docker ps --filter "name=^$project-server-" --format '{{.Names}}' | sed -n 's/.*-server-\([0-9]*\)-1$/\1/p' | sort; }

roles() {
    writer= standby=
    for n in $(servers); do
        if writable "$n"; then
            writer=$n
        elif streaming "$n"; then
            standby=$n
        fi
    done
}

wait_pair() {
    local limit=$1 start
    start=$(now)
    while :; do
        roles
        [ -n "$writer" ] && [ -n "$standby" ] && return 0
        if perl -e "exit !($(now) - $start > $limit)"; then
            return 1
        fi
        sleep 2
    done
}

caught_up() {
    local want
    want=$(q "$writer" "select pg_current_wal_lsn()")
    for _ in $(seq 60); do
        [ "$(q "$standby" "select pg_last_wal_replay_lsn() >= '$want'")" = t ] && return 0
        sleep 1
    done
    return 1
}

count() { q "$1" "select count(*) from drill"; }

watch_split() {
    local old=$1 new=$2 seconds=$3 start fence= promote= wrote=0 t
    start=$(now)
    while perl -e "exit !($(now) - $start < $seconds)"; do
        t=$(now)
        if [ -z "$fence" ]; then
            if q "$old" "insert into drill values ('$label', now())" >/dev/null 2>&1 && writable "$old"; then
                wrote=$((wrote + 1))
            else
                fence=$(perl -e "printf '%.1f', $t - $start")
            fi
        fi
        if [ -z "$promote" ] && writable "$new"; then
            promote=$(perl -e "printf '%.1f', $t - $start")
        fi
        [ -n "$fence" ] && [ -n "$promote" ] && break
        sleep 0.5
    done
    fenced_at=$fence promoted_at=$promote lost_writes=$wrote
}

setup() {
    say "waiting for a writer and a streaming standby"
    wait_pair 300 || { fail "no healthy pair to start from"; exit 1; }
    q "$writer" "create table if not exists drill (label text, at timestamptz)" >/dev/null
    say "writer is server-$writer, standby is server-$standby"
}

drill_partition() {
    label=partition
    setup
    local old=$writer new=$standby
    q "$old" "insert into drill select 'before-partition', now() from generate_series(1, 1000)" >/dev/null
    caught_up || fail "the standby didn't catch up before the drill"
    local safe
    safe=$(count "$old")
    say "cutting server-$old off the network"
    docker network disconnect "$network" "$(srv "$old")"
    watch_split "$old" "$new" 120
    say "the old writer refused writes after ${fenced_at:-never}s, the standby took writes after ${promoted_at:-never}s, $lost_writes writes landed on the cut-off copy first"
    if [ -n "$fenced_at" ] && [ -n "$promoted_at" ] && perl -e "exit !($fenced_at < $promoted_at)"; then
        pass "the cut-off writer went read-only before the standby took over"
    else
        fail "fence ${fenced_at:-never}s vs takeover ${promoted_at:-never}s"
    fi
    if [ "$(count "$new")" -ge "$safe" ]; then
        pass "every write the standby had received survived ($safe rows)"
    else
        fail "the new writer has $(count "$new") rows, expected at least $safe"
    fi
    q "$new" "insert into drill values ('after-takeover', now())" >/dev/null || fail "the new writer refused a write"
    say "reconnecting server-$old"
    docker network connect "$network" "$(srv "$old")"
    local start
    start=$(now)
    sleep 10
    wait_pair 300 || { fail "no healthy writer and standby after reconnecting"; return; }
    pass "a writer and a standby are healthy $(perl -e "printf '%.0f', $(now) - $start")s after reconnecting (writer server-$writer, standby server-$standby)"
    if docker exec "$(srv "$old")" sh -c 'cat /var/lib/innos/backups/main/*/backup.json 2>/dev/null' | grep -q '"kind": *"before_restore"'; then
        pass "server-$old backed up its copy before giving it up"
    else
        fail "no before_restore backup of the old writer's copy on server-$old"
    fi
    caught_up || fail "the standby didn't catch up after reconnecting"
    if [ "$(count "$writer")" = "$(count "$standby")" ]; then
        pass "both copies match ($(count "$writer") rows)"
    else
        fail "copies differ: server-$writer $(count "$writer"), server-$standby $(count "$standby")"
    fi
}

drill_kill() {
    label=kill
    setup
    local old=$writer new=$standby
    q "$old" "insert into drill select 'before-kill', now() from generate_series(1, 1000)" >/dev/null
    caught_up || fail "the standby didn't catch up before the drill"
    local safe start
    safe=$(count "$old")
    say "stopping server-$old"
    start=$(now)
    docker stop -t 0 "$(srv "$old")" >/dev/null
    while ! writable "$new"; do
        if perl -e "exit !($(now) - $start > 180)"; then
            fail "the standby never took over"
            docker start "$(srv "$old")" >/dev/null
            return
        fi
        sleep 1
    done
    pass "server-$new took writes $(perl -e "printf '%.0f', $(now) - $start")s after server-$old died"
    [ "$(count "$new")" -ge "$safe" ] && pass "no received write was lost ($safe rows)" || fail "rows went missing"
    say "starting server-$old again"
    docker start "$(srv "$old")" >/dev/null
    start=$(now)
    while ! streaming "$old"; do
        if perl -e "exit !($(now) - $start > 300)"; then
            fail "server-$old never became a standby again"
            return
        fi
        sleep 3
    done
    pass "server-$old came back as the standby after $(perl -e "printf '%.0f', $(now) - $start")s"
}

drill_freeze() {
    label=freeze
    setup
    local old=$writer new=$standby
    say "freezing server-$old for 60s"
    docker pause "$(srv "$old")" >/dev/null
    sleep 60
    docker unpause "$(srv "$old")" >/dev/null
    local start t accepted=0
    start=$(now)
    while perl -e "exit !($(now) - $start < 20)"; do
        if q "$old" "insert into drill values ('$label', now())" >/dev/null 2>&1 && writable "$old"; then
            accepted=$((accepted + 1))
        else
            break
        fi
        sleep 0.3
    done
    t=$(perl -e "printf '%.1f', $(now) - $start")
    if writable "$new"; then
        pass "server-$new took over while server-$old was frozen"
    else
        fail "nobody took over during the freeze"
    fi
    if perl -e "exit !($t < 5)"; then
        pass "the thawed writer stopped taking writes ${t}s after it woke ($accepted writes got in first)"
    else
        fail "the thawed writer kept taking writes for ${t}s"
    fi
    start=$(now)
    while ! streaming "$old"; do
        if perl -e "exit !($(now) - $start > 300)"; then
            fail "server-$old never became a standby again"
            return
        fi
        sleep 3
    done
    pass "server-$old follows again after $(perl -e "printf '%.0f', $(now) - $start")s"
}

drill_blip() {
    label=blip
    setup
    local old=$writer
    say "restarting server-$old quickly"
    docker restart -t 5 "$(srv "$old")" >/dev/null
    sleep 60
    roles
    if [ "$writer" = "$old" ]; then
        pass "a short restart didn't move writes"
    else
        fail "writes moved to server-${writer:-nobody} after a short restart"
    fi
}

for drill in "${@:-partition kill freeze blip}"; do
    for one in $drill; do
        say "=== $one"
        "drill_$one"
    done
done
exit $failed
