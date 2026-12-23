#!/usr/bin/env bash
set -uo pipefail

# Runs failover drills against the bed from docker/drill.sh: a witness, two servers, a `[databases.main]`
# Postgres with `copies = 2`, and a `client` service on both servers that writes through the mesh.

project=${INNOS_CLUSTER_PROJECT:-innos-drill}
network=${project}_default
here=$(cd "$(dirname "$0")" && pwd)
sync=${DRILL_SYNC:-true}
logs=${DRILL_LOGS:-/tmp/innos-drill-logs}
lease=${DRILL_LEASE:-5}
fence_max=${DRILL_FENCE_MAX:-6.5}
hold_max=${DRILL_HOLD_MAX:-30}
takeover_max=${DRILL_TAKEOVER_MAX:-30}
fault_seconds=${DRILL_FAULT_SECONDS:-60}
failed=0
followers=()

srv() { echo "$project-server-$1-1"; }
now() { perl -MTime::HiRes=time -e 'printf "%.3f", time'; }
vmnow() { docker exec "$(srv "$1")" date +%s.%N; }
since() { perl -e "printf '%.1f', $(now) - $1"; }
say() { printf '%s  %s\n' "$(date +%H:%M:%S)" "$*"; }
pass() { say "PASS $*"; }
fail() { say "FAIL $*"; failed=1; }
other() { [ "$1" = 1 ] && echo 2 || echo 1; }

db() { docker exec "$(srv "$1")" docker ps --filter label=innos.database --format '{{.Names}}' 2>/dev/null | head -1; }

q() {
    local c
    c=$(db "$1")
    [ -n "$c" ] || return 1
    timeout 5 docker exec "$(srv "$1")" docker exec "$c" \
        psql -U app -d "${3:-app}" -h /var/run/postgresql -AtX -v ON_ERROR_STOP=1 -c "$2" 2>&1
}

writable() { [ "$(q "$1" "select not pg_is_in_recovery() and current_setting('default_transaction_read_only') = 'off'")" = t ]; }
streaming() { [ "$(q "$1" "select coalesce((select status from pg_stat_wal_receiver), '')")" = streaming ]; }
instance() { q "$1" "select extract(epoch from pg_postmaster_start_time())"; }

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

client() {
    timeout 10 docker exec "$(srv "$1")" docker ps --filter status=running --format '{{.Names}}' 2>/dev/null | grep -m1 '^innos-client-'
}

in_client() {
    local n=$1 c
    shift
    c=$(client "$n") || return 1
    docker exec "$(srv "$n")" docker exec "$c" "$@"
}

acking() {
    local c n
    c=$(client "$1") || return 1
    n=$(timeout 10 docker exec "$(srv "$1")" docker logs --since "$(perl -e "printf '%.1f', $(vmnow "$1") - 3")" "$c" 2>&1 | grep -c '^ack ')
    [ "${n:-0}" -gt 0 ]
}

wait_clients() {
    local limit=$1 start n
    start=$(now)
    for n in $(servers); do
        until acking "$n"; do
            if perl -e "exit !($(now) - $start > $limit)"; then
                return 1
            fi
            sleep 2
        done
    done
}

follow() {
    local n=$1 from=$2 c
    c=$(client "$n") || { say "no client on server-$n"; return; }
    docker exec "$(srv "$n")" timeout 1800 docker logs -f --since "$from" "$c" >"$dir/acks-$n.log" 2>&1 &
    followers+=($!)
}

unfollow() {
    sleep 1
    [ ${#followers[@]} -gt 0 ] && kill "${followers[@]}" 2>/dev/null
    wait "${followers[@]}" 2>/dev/null
    followers=()
}

probe() {
    local n=$1
    in_client "$n" bash /tmp/client.sh probe "probe-$label-$(date +%s)" >"$dir/probe.log" 2>&1
}

present() {
    local n start
    start=$(now)
    while perl -e "exit !($(now) - $start < 60)"; do
        for n in "$@"; do
            in_client "$n" bash -c 'psql "$DATABASE_URL" -AtX -v ON_ERROR_STOP=1 -c "select tag || chr(32) || id from acks where at >= to_timestamp($1)"' \
                _ "$(perl -e "printf '%.0f', $since - 60")" >"$dir/present.txt" 2>>"$dir/present.err" && return 0
        done
        sleep 2
    done
    rm -f "$dir/present.txt"
    return 1
}

judge() {
    local line status=0
    while IFS= read -r line; do
        case "$line" in
            PASS*) pass "${line#PASS }" ;;
            FAIL*) fail "${line#FAIL }"; status=1 ;;
            info*) say "${line#info }" ;;
            *) say "$line" ;;
        esac
    done < <(python3 -I "$here/drill-acks.py" --acks "$dir"/acks-*.log --present "$dir/present.txt" \
        --cut "$cut" --end "$end" --old "$old_instance" --sync "$sync" "$@" 2>&1 || echo "FAIL the ack checker crashed")
    return $status
}

begin() {
    label=$1
    dir=$logs/$label
    rm -rf "$dir"
    mkdir -p "$dir"
    say "waiting for a writer, a streaming standby and clients acknowledging on both servers"
    wait_pair 300 || { fail "no healthy pair to start from"; return 1; }
    wait_clients 300 || { fail "the clients aren't acknowledging writes"; return 1; }
    old=$writer new=$standby
    old_instance=$(instance "$old")
    say "writer is server-$old, standby is server-$new"
    since=$(vmnow "$new")
    since=$(perl -e "printf '%.3f', $since - 1")
    for n in $(servers); do
        follow "$n" "$since"
    done
    sleep 5
}

mark() {
    cut=$(vmnow "$new")
}

finish() {
    end=$(vmnow "$1")
    unfollow
}

wait_writable() {
    local n=$1 limit=$2 start
    start=$(now)
    until writable "$n"; do
        perl -e "exit !($(now) - $start > $limit)" && return 1
        sleep 0.5
    done
}

wait_until() {
    local at=$1 n=$2
    while perl -e "exit !($(vmnow "$n") < $at)"; do sleep 0.5; done
}

rejoin() {
    local start
    start=$(now)
    sleep 5
    if ! wait_pair 300; then
        fail "no healthy writer and standby after the fault ended"
        return 1
    fi
    pass "a writer and a standby are healthy $(since "$start")s after the fault ended (writer server-$writer, standby server-$standby)"
    if wait_clients 60; then
        pass "clients on both servers acknowledge writes again"
    else
        fail "clients didn't resume acknowledging writes after the fault ended"
    fi
}

copies_match() {
    local mark a b
    mark=$(vmnow "$writer")
    sleep 1
    caught_up || fail "the standby didn't catch up"
    a=$(q "$writer" "select count(*) from acks where at < to_timestamp($mark)" drill)
    b=$(q "$standby" "select count(*) from acks where at < to_timestamp($mark)" drill)
    if [[ $a =~ ^[0-9]+$ ]] && [ "$a" = "$b" ]; then
        pass "both copies match ($a rows)"
    else
        fail "copies differ: server-$writer $a, server-$standby $b"
    fi
}

split() {
    local stop=$1 n
    begin "$label" || return 1
    if [ "$stop" = burst ]; then
        for n in 1 2 3 4; do
            in_client "$old" setsid bash -c "echo \$\$ > /tmp/burst-$n.pid; DRILL_PACE=0 exec bash /tmp/client.sh stream burst-$label-$n > /tmp/burst-$n.log 2>&1" &
        done
        sleep 3
    fi
    say "cutting server-$old off the network"
    mark
    docker network disconnect "$network" "$(srv "$old")"
    (sleep 2; probe "$new") &
    local prober=$!
    if wait_writable "$new" 60; then
        say "server-$new is writable $(perl -e "printf '%.1f', $(vmnow "$new") - $cut")s after the cut"
    else
        say "server-$new never became writable"
    fi
    wait "$prober"
    wait_until "$(perl -e "print $cut + $fence_max + 10")" "$new"
    finish "$new"
    if [ "$stop" = burst ]; then
        for n in 1 2 3 4; do
            in_client "$old" bash -c "kill -- -\$(cat /tmp/burst-$n.pid); cat /tmp/burst-$n.log" >"$dir/acks-burst-$n.log" 2>/dev/null
        done
    fi
    present "$new"
    judge --takeover required --fence-max "$fence_max" --takeover-min "$lease" --takeover-max "$takeover_max" \
        --probe "$dir/probe.log" --hold-max "$hold_max"
    say "reconnecting server-$old"
    docker network connect "$network" "$(srv "$old")"
}

drill_partition() {
    label=partition
    split plain || return
    rejoin || return
    if docker exec "$(srv "$old")" sh -c 'cat /var/lib/innos/backups/main/*/backup.json 2>/dev/null' | grep -q '"kind": *"before_restore"'; then
        pass "server-$old backed up its copy before giving it up"
    else
        fail "no before_restore backup of the old writer's copy on server-$old"
    fi
    copies_match
}

drill_stream() {
    label=stream
    split burst || return
    rejoin
}

drill_kill() {
    label=kill
    begin "$label" || return
    say "stopping server-$old"
    mark
    docker stop -t 0 "$(srv "$old")" >/dev/null
    (sleep 2; probe "$new") &
    local prober=$!
    wait_writable "$new" 60 || say "server-$new never became writable"
    wait "$prober"
    wait_until "$(perl -e "print $cut + 15")" "$new"
    finish "$new"
    present "$new"
    judge --takeover required --takeover-min "$lease" --takeover-max "$takeover_max" \
        --probe "$dir/probe.log" --hold-max "$hold_max"
    say "starting server-$old again"
    docker start "$(srv "$old")" >/dev/null
    local start
    start=$(now)
    while ! streaming "$old"; do
        if perl -e "exit !($(now) - $start > 300)"; then
            fail "server-$old never became a standby again"
            return
        fi
        sleep 3
    done
    pass "server-$old came back as the standby after $(since "$start")s"
}

drill_freeze() {
    label=freeze
    begin "$label" || return
    local seconds=${DRILL_FREEZE_SECONDS:-30}
    say "freezing server-$old for ${seconds}s"
    mark
    docker pause "$(srv "$old")" >/dev/null
    (sleep 2; probe "$new") &
    local prober=$!
    wait_until "$(perl -e "print $cut + $seconds")" "$new"
    docker unpause "$(srv "$old")" >/dev/null
    say "thawed server-$old"
    wait "$prober"
    sleep 15
    finish "$new"
    rejoin
    present "$new" "$old"
    judge --takeover required --takeover-min "$lease" --takeover-max "$takeover_max" \
        --probe "$dir/probe.log" --hold-max "$hold_max"
}

drill_blip() {
    label=blip
    begin "$label" || return
    local seconds=${DRILL_BLIP_SECONDS:-2}
    say "cutting server-$old off for ${seconds}s, less than the ${lease}s lease"
    mark
    docker network disconnect "$network" "$(srv "$old")"
    sleep "$seconds"
    docker network connect "$network" "$(srv "$old")"
    sleep 20
    finish "$old"
    present "$old" "$new"
    judge --takeover forbidden
    roles
    if [ "$writer" = "$old" ]; then
        pass "a ${seconds}s blip didn't move writes"
    else
        fail "writes moved to server-${writer:-nobody} after a ${seconds}s blip"
    fi
}

fault() {
    local what=$1 apply=$2 clear=$3
    begin "$label" || return 1
    say "$what for ${fault_seconds}s"
    mark
    if ! docker exec "$(srv "$old")" sh -c "$apply"; then
        fail "couldn't apply the fault"
        docker exec "$(srv "$old")" sh -c "$clear"
        unfollow
        return 1
    fi
    wait_until "$(perl -e "print $cut + $fault_seconds")" "$new"
    docker exec "$(srv "$old")" sh -c "$clear" || fail "couldn't clear the fault"
    say "cleared the fault"
    rejoin
    finish "$writer"
    present "$new" "$old"
    judge --takeover any
    copies_match
}

drill_lossy() {
    label=lossy
    fault "dropping 30% of packets and adding 200ms of delay on the writer" \
        "tc qdisc add dev eth0 root netem loss 30% delay 200ms" \
        "tc qdisc del dev eth0 root"
}

drill_oneway() {
    label=oneway
    roles
    local to
    to=$(docker inspect -f "{{(index .NetworkSettings.Networks \"$network\").IPAddress}}" "$(srv "${standby:-$(other "${writer:-1}")}")")
    fault "dropping everything the writer sends to the standby at $to, while it still reaches the witness" \
        "iptables -I OUTPUT -d $to -j DROP" \
        "iptables -D OUTPUT -d $to -j DROP"
}

fill() {
    docker exec "$(srv "$1")" sh -c 'f=/var/lib/docker/volumes/drill-fill; fallocate -l "$(($(df -k --output=avail /var/lib/docker/volumes | tail -1) - 8192))K" $f; dd if=/dev/zero of=$f.tail bs=1M 2>/dev/null; df -h /var/lib/docker/volumes | tail -1'
}

unfill() { docker exec "$(srv "$1")" rm -f /var/lib/docker/volumes/drill-fill /var/lib/docker/volumes/drill-fill.tail; }

drill_diskfull() {
    label=diskfull
    local seconds=${DRILL_DISKFULL_SECONDS:-30} n
    begin "$label" || return
    for n in "$new" "$old"; do
        docker exec "$(srv "$n")" mountpoint -q /var/lib/docker/volumes || { fail "server-$n has no drill disk; set INNOS_DRILL_DISK"; unfollow; return; }
    done
    mark
    say "filling the standby's disk on server-$new for ${seconds}s: $(fill "$new")"
    sleep "$seconds"
    unfill "$new"
    say "freed server-$new"
    rejoin
    local target=$writer
    say "filling the writer's disk on server-$target for ${seconds}s: $(fill "$target")"
    sleep "$seconds"
    unfill "$target"
    say "freed server-$target"
    rejoin
    finish "$writer"
    present "$new" "$old"
    judge --takeover any
    copies_match
}

drill_settle() {
    local start
    start=$(now)
    if wait_pair 900 && wait_clients 600; then
        say "a writer, a standby and both clients are up after $(since "$start")s"
    else
        fail "the bed never settled"
        exit 1
    fi
}

all="partition stream kill freeze blip lossy oneway diskfull"
for drill in "${@:-$all}"; do
    for one in $drill; do
        say "=== $one"
        "drill_$one"
    done
done
exit $failed
