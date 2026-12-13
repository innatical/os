#!/bin/sh
# One-off: moves a test machine's database from the old 27 migrations to the squashed ones.
set -eu

leave=no
config=/etc/innos/config.json
for arg in "$@"; do
    case $arg in
        --leave-cluster) leave=yes ;;
        *) config=$arg ;;
    esac
done
data=$(sed -n 's/.*"data_dir"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$config" 2>/dev/null | head -n 1)
data=${data:-/var/lib/innos}
db="$data/innos.db"
desktop=no
[ -f /etc/systemd/system/innos-desktop.service ] && desktop=yes

[ -f "$db" ] || { echo "There's no database at $db."; exit 1; }
[ -w "$db" ] || { echo "Run this as root."; exit 1; }
if ! command -v sqlite3 >/dev/null; then
    apt-get update -qq && apt-get install -y -qq sqlite3
fi

top=$(sqlite3 "$db" "SELECT max(version) FROM _sqlx_migrations")
case $top in
    27) ;;
    1 | 1001)
        echo "This database is already squashed."
        exit 0
        ;;
    *)
        echo "This database is at migration $top, not 27. Run the last build from before the squash once, then run this again."
        exit 1
        ;;
esac

if [ -f "$data/cluster/identity.json" ] && [ "$leave" = no ]; then
    echo "This server is in a cluster, and the cluster's saved state uses the old names. Run this again with --leave-cluster to set the cluster aside. The server keeps its services, files and people and runs on its own, and you can start a new cluster after updating."
    exit 1
fi

running=no
if command -v systemctl >/dev/null && systemctl is-active --quiet innos; then
    running=yes
    systemctl stop innos
fi

backup="$db.before-squash-$(date +%Y%m%d%H%M%S)"
sqlite3 "$db" ".backup '$backup'"
echo "Backed up the database to $backup."

core=e62769342353c4a640d3ea0cab8f5756b4b6a9a0ac24e9238f2e3269ce39c7bf0c963012e066f993bfc37ce1fc47909a
server=704be3011695eebcf332b4cd2dd846ca59c4ce2ce8583d917aac3bf92b0553966b936adaedf9c00952d5788b2beb56e9

if [ "$desktop" = yes ]; then
    sqlite3 "$db" <<SQL
BEGIN;
DROP TABLE app_access;
DROP TABLE app_installs;
DROP TABLE deployed;
DROP TABLE backup_schedule;
DROP TABLE backup_app_policies;
DROP TABLE backup_target;
DROP TABLE link;
DROP TABLE members;
DROP TABLE visits;
DROP TABLE dev_tokens;
DROP TABLE file_passwords;
DELETE FROM _sqlx_migrations;
INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
VALUES (1, 'core', 1, X'$core', 0);
COMMIT;
SQL
else
    sqlite3 "$db" <<SQL
BEGIN;
ALTER TABLE app_access RENAME TO service_access;
ALTER TABLE app_installs RENAME TO service_installs;
ALTER TABLE backup_app_policies RENAME TO backup_service_policies;
ALTER TABLE backup_service_policies RENAME COLUMN app TO service;
ALTER TABLE deployed RENAME COLUMN service TO background;
DELETE FROM _sqlx_migrations;
INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
VALUES (1, 'core', 1, X'$core', 0), (1001, 'server', 1, X'$server', 0);
COMMIT;
SQL
    if [ "$leave" = yes ] && [ -d "$data/cluster" ]; then
        mv "$data/cluster" "$data/cluster.before-squash"
        echo "Moved the cluster's state to $data/cluster.before-squash."
    fi
    if [ -d "$data/apps" ] && [ ! -e "$data/services" ]; then
        mv "$data/apps" "$data/services"
        find "$data/services" -maxdepth 2 -name '*.yaml' -exec sed -i "s#$data/apps/#$data/services/#g" {} +
        echo "Moved $data/apps to $data/services."
    fi
fi

echo "Done."
if [ "$running" = yes ]; then
    echo "Install the new innos build, then start it with: systemctl start innos"
fi
