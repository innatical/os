at=$1; data=/var/lib/mysql; keep=/innos-backup/keep; t=/tmp/replay; rm -rf $t; mkdir -p $t $keep; chown mysql:mysql $t
quote() { printf '%s' "$1" | sed 's/\\/\\\\/g; s/'"'"'/&&/g'; }
root=$(quote "$MYSQL_ROOT_PASSWORD"); app=$(quote "$MYSQL_PASSWORD")
printf "SET sql_log_bin = 0;\nALTER USER IF EXISTS 'root'@'localhost' IDENTIFIED BY '%s';\nALTER USER IF EXISTS 'root'@'%%' IDENTIFIED BY '%s';\nALTER USER IF EXISTS 'app'@'%%' IDENTIFIED BY '%s';\n" "$root" "$root" "$app" > $t/users.sql
chown mysql:mysql $t/users.sql; chown -R mysql:mysql $data
q() { MYSQL_PWD="$MYSQL_ROOT_PASSWORD" mysql -uroot -S $t/sock -N -B -e "$1"; }
start() { mysqld --user=mysql --persisted-globals-load=OFF --skip-networking --mysqlx=OFF --socket=$t/sock --pid-file=$t/pid --gtid-mode=ON --enforce-gtid-consistency=ON --server-id=4294967290 --skip-replica-start --relay-log=innos-replay --relay-log-purge=OFF --replica-parallel-workers=0 --init-file=$t/users.sql "$@" >>$t/log 2>&1 & pid=$!
 until q 'select 1' >/dev/null 2>&1; do kill -0 $pid 2>/dev/null || return 1; sleep 1; done; }
stop() { kill $pid; wait $pid; }
fail() { grep -E 'ERROR|error' $t/log | tail -n 10 >&2; [ -n "$1" ] && echo "$1" >&2; exit 1; }
cat > $t/find.py <<'PY'
import os, struct, sys
keep, at = "/innos-backup/keep", int(os.environ["AT"])
names = sorted((n for n in os.listdir(keep) if n.startswith("binlog.") and n[7:].isdigit()), key=lambda n: int(n[7:]))
stop = None
for i, name in enumerate(names):
    with open(os.path.join(keep, name), "rb") as f:
        size = os.fstat(f.fileno()).st_size
        pos, group = 4, 4
        while pos + 19 <= size:
            f.seek(pos)
            when, kind, _, length = struct.unpack("<IBII", f.read(13))
            if length < 19 or pos + length > size:
                break
            if kind in (33, 34, 42):
                group = pos
            if when >= at and kind not in (15, 35, 3, 4):
                stop = (i, group)
                break
            pos += length
    if stop:
        break
    last = (i, pos)
if names:
    i, pos = stop or last
    print(i + 1, pos)
PY
python=$(ls /usr/lib*/mysqlsh/bin/python3* 2>/dev/null | head -n 1); [ -n "$python" ] || fail "this MySQL image has no Python to read the change log with"
found=$(AT=$at "$python" -I $t/find.py) || fail "the change log couldn't be read"
if [ -n "$found" ]; then
 set -- $found; n=0
 for f in $(ls $keep | grep -E '^binlog\.[0-9]+$' | sort -t. -k2 -n); do n=$((n+1)); [ $n -le $1 ] || break; r=innos-replay.$(printf %06d $n); cp $keep/$f $data/$r; echo ./$r; done > $data/innos-replay.index
 last=innos-replay.$(printf %06d $1); chown mysql:mysql $data/innos-replay.*
 start || fail
  q "CHANGE REPLICATION SOURCE TO RELAY_LOG_FILE='innos-replay.000001', RELAY_LOG_POS=4, SOURCE_HOST='innos-replay'; START REPLICA SQL_THREAD UNTIL RELAY_LOG_FILE='$last', RELAY_LOG_POS=$2" || fail
 while [ "$(q 'select service_state from performance_schema.replication_applier_status')" = ON ]; do sleep 1; done
 problem=$(q "select last_error_message from performance_schema.replication_applier_status_by_worker where last_error_number <> 0")
 [ -z "$problem" ] || fail "$problem"
  q "RESET REPLICA ALL" || fail; stop; rm -f $data/innos-replay.*
fi
start || fail; stop; rm -rf $keep
