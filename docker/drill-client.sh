#!/usr/bin/env bash
set -u

mode=${1:-stream}
tag=${2:-$(hostname)}
stall=${DRILL_STALL:-3}
pace=${DRILL_PACE:-0.01}
ddl="create table if not exists acks (tag text not null, id bigint not null, at timestamptz not null default clock_timestamp(), primary key (tag, id));"
ret="returning id || '|' || extract(epoch from pg_postmaster_start_time())"

feed() {
    local base=$1 i=0
    echo "$ddl"
    while :; do
        i=$((i + 1))
        echo "insert into acks (tag, id) values ('$tag', $((base + i))) $ret;"
        [ "$pace" = 0 ] || sleep "$pace"
    done
}

stamp() {
    local line
    while IFS= read -r line; do
        if [[ $line =~ ^([0-9]+)\|([0-9.]+)$ ]]; then
            : >"$beat"
            echo "ack $tag ${BASH_REMATCH[1]} $EPOCHREALTIME ${BASH_REMATCH[2]}"
        elif [ -n "$line" ]; then
            echo "note $tag $EPOCHREALTIME $line"
        fi
    done
}

stream() {
    beat=/tmp/drill-beat-$tag
    local session=0 pid base
    while :; do
        session=$((session + 1))
        base=${EPOCHREALTIME/./}
        echo "session $tag $session start $EPOCHREALTIME"
        : >"$beat"
        psql "$DATABASE_URL" -AtqX -v ON_ERROR_STOP=1 -c 'set statement_timeout = 2000' -f <(feed "$base") \
            > >(stamp) 2>&1 &
        pid=$!
        while kill -0 "$pid" 2>/dev/null; do
            sleep 0.5
            if [ $(($(date +%s) - $(stat -c %Y "$beat"))) -ge "$stall" ]; then
                kill "$pid" 2>/dev/null
                echo "session $tag $session stalled $EPOCHREALTIME"
                break
            fi
        done
        wait "$pid" 2>/dev/null
        echo "session $tag $session end $EPOCHREALTIME"
        sleep 0.2
    done
}

probe() {
    local start out rc
    start=$EPOCHREALTIME
    out=$(timeout "${DRILL_PROBE_TIMEOUT:-40}" psql "$DATABASE_URL" -AtqX -v ON_ERROR_STOP=1 \
        -c "$ddl" -c "insert into acks (tag, id) values ('$tag', 1) $ret" 2>&1)
    rc=$?
    echo "probe $tag $start $EPOCHREALTIME $rc ${out##*|}"
    [ $rc = 0 ] || echo "$out" >&2
}

case "$mode" in
    stream) stream ;;
    probe) probe ;;
    *) echo "usage: drill-client.sh stream|probe [tag]" >&2; exit 2 ;;
esac
