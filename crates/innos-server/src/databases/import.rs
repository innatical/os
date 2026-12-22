use axum::http::StatusCode;
use serde::Serialize;

use innos::error::AppError;

pub const NAME: &str = "innos_import";

const PRELUDE: &str = r#"set -eu
T="psql -U app -h /var/run/postgresql -AtXq -v ON_ERROR_STOP=1"
fail() { echo "innos-import: $*"; exit 3; }
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
"#;

const SOURCE: &str = r#"s() { PGOPTIONS='-c default_transaction_read_only=off' psql "$src" -AtXq -v ON_ERROR_STOP=1 "$@" </dev/null; }
sx() { PGOPTIONS='-c default_transaction_read_only=off' psql "$src" -AtXq -v ON_ERROR_STOP=1; }
"#;

const SUBSCRIBED: &str = r#"here="subdbid = (select oid from pg_database where datname = current_database())"
src=$($T -d "{D}" -c "select subconninfo from pg_subscription where subname = 'innos_import' and $here")
slot=$($T -d "{D}" -c "select subslotname from pg_subscription where subname = 'innos_import' and $here")
[ -n "$src" ] || fail no_import
"#;

const HANDOVER: &str = r#"DO $$
DECLARE r record;
BEGIN
  FOR r IN SELECT n.nspname FROM pg_namespace n
    WHERE n.nspname !~ '^pg_' AND n.nspname NOT IN ('information_schema', 'public')
      AND NOT EXISTS (SELECT FROM pg_depend d WHERE d.classid = 'pg_namespace'::regclass AND d.objid = n.oid AND d.deptype = 'e')
  LOOP
    EXECUTE format('ALTER SCHEMA %I OWNER TO %I', r.nspname, '{D}');
  END LOOP;
  FOR r IN SELECT c.oid::regclass AS name, c.relkind FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE n.nspname !~ '^pg_' AND n.nspname <> 'information_schema' AND c.relkind IN ('r', 'p', 'v', 'm', 'f', 'S')
      AND NOT EXISTS (SELECT FROM pg_depend d WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid
        AND (d.deptype = 'e' OR (c.relkind = 'S' AND d.deptype IN ('i', 'a'))))
  LOOP
    EXECUTE format(CASE r.relkind
      WHEN 'S' THEN 'ALTER SEQUENCE %s OWNER TO %I'
      WHEN 'v' THEN 'ALTER VIEW %s OWNER TO %I'
      WHEN 'm' THEN 'ALTER MATERIALIZED VIEW %s OWNER TO %I'
      WHEN 'f' THEN 'ALTER FOREIGN TABLE %s OWNER TO %I'
      ELSE 'ALTER TABLE %s OWNER TO %I' END, r.name, '{D}');
  END LOOP;
  FOR r IN SELECT p.oid::regprocedure AS name, p.prokind FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
    WHERE n.nspname !~ '^pg_' AND n.nspname <> 'information_schema'
      AND NOT EXISTS (SELECT FROM pg_depend d WHERE d.classid = 'pg_proc'::regclass AND d.objid = p.oid AND d.deptype = 'e')
  LOOP
    EXECUTE format(CASE r.prokind
      WHEN 'p' THEN 'ALTER PROCEDURE %s OWNER TO %I'
      WHEN 'a' THEN 'ALTER AGGREGATE %s OWNER TO %I'
      ELSE 'ALTER FUNCTION %s OWNER TO %I' END, r.name, '{D}');
  END LOOP;
  FOR r IN SELECT t.oid::regtype AS name, t.typtype FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace
    WHERE n.nspname !~ '^pg_' AND n.nspname <> 'information_schema' AND t.typtype IN ('e', 'd', 'r', 'c')
      AND (t.typtype <> 'c' OR (SELECT c.relkind FROM pg_class c WHERE c.oid = t.typrelid) = 'c')
      AND NOT EXISTS (SELECT FROM pg_depend d WHERE d.classid = 'pg_type'::regclass AND d.objid = t.oid AND d.deptype = 'e')
  LOOP
    EXECUTE format(CASE r.typtype WHEN 'd' THEN 'ALTER DOMAIN %s OWNER TO %I' ELSE 'ALTER TYPE %s OWNER TO %I' END, r.name, '{D}');
  END LOOP;
END $$;
"#;

const START: &str = r#"read -r src
sv=$(s -c 'show server_version_num' 2>"$tmp/err") || fail unreachable "$(tail -1 "$tmp/err")"
tv=$($T -d app -c 'show server_version_num')
[ $((sv / 10000)) -le $((tv / 10000)) ] || fail newer_source "$((sv / 10000))"
[ "$(s -c 'select rolsuper from pg_roles where rolname = current_user')" = t ] || fail not_superuser
level=$(s -c 'show wal_level')
[ "$level" = logical ] || fail wal_level "$level"
[ "$($T -d app -c "select count(*) from pg_subscription s join pg_database d on d.oid = s.subdbid where s.subname = 'innos_import' and d.datname = '{D}'")" = 0 ] || { echo started; exit 0; }
$T -d app <<'SQL'
SELECT format('CREATE ROLE %I NOLOGIN', '{D}') WHERE NOT EXISTS (SELECT FROM pg_roles WHERE rolname = '{D}')\gexec
SELECT format('CREATE DATABASE %I OWNER %I', '{D}', '{D}') WHERE NOT EXISTS (SELECT FROM pg_database WHERE datname = '{D}')\gexec
SQL
[ "$($T -d "{D}" -c "select count(*) from pg_class c join pg_namespace n on n.oid = c.relnamespace where c.relkind in ('r', 'p') and n.nspname !~ '^pg_' and n.nspname <> 'information_schema'")" = 0 ] || fail not_empty
keyless=$(s -c "select string_agg(format('%I.%I', n.nspname, c.relname), ' ' order by 1) from pg_class c join pg_namespace n on n.oid = c.relnamespace where c.relkind in ('r', 'p') and c.relpersistence = 'p' and n.nspname !~ '^pg_' and n.nspname <> 'information_schema' and (c.relreplident = 'n' or (c.relreplident = 'd' and not exists (select from pg_index i where i.indrelid = c.oid and i.indisprimary)))")
if [ -n "$keyless" ]; then
  [ "{FULL}" = yes ] || fail keyless "$keyless"
  for table in $keyless; do s -c "alter table $table replica identity full"; done
fi
for extension in $(s -c "select extname from pg_extension where extname <> 'plpgsql'"); do
  $T -d "{D}" -c "create extension if not exists \"$extension\" cascade" 2>/dev/null || fail missing_extension "$extension"
done
pg_dump "$src" --schema-only --no-owner --no-privileges --no-publications --no-subscriptions --no-security-labels --no-tablespaces >"$tmp/schema.sql" 2>"$tmp/err" || fail dump_failed "$(tail -1 "$tmp/err")"
$T -d "{D}" --single-transaction -f "$tmp/schema.sql" >"$tmp/err" 2>&1 || fail schema_failed "$(grep -m1 ERROR "$tmp/err" || tail -1 "$tmp/err")"
$T -d "{D}" -f - <<'SQL'
{HANDOVER}SQL
[ -n "$(s -c "select 1 from pg_publication where pubname = 'innos_import'")" ] || s -c "create publication innos_import for all tables with (publish_via_partition_root = true)"
s -c "select pg_drop_replication_slot(slot_name) from pg_replication_slots where slot_name = '{SLOT}' and not active" >/dev/null
printf '%s\n' "create subscription innos_import connection :'src' publication innos_import with (slot_name = '{SLOT}', copy_data = true);" | $T -d "{D}" -v src="$src" 2>"$tmp/err" || fail subscribe_failed "$(tail -1 "$tmp/err")"
echo started
"#;

const STATUS: &str = r#"set +e
$T -d app -F '|' -c "select d.datname, s.subslotname, s.subenabled from pg_subscription s join pg_database d on d.oid = s.subdbid where s.subname = 'innos_import'" | while IFS='|' read -r d slot enabled; do
  here="subdbid = (select oid from pg_database where datname = current_database())"
  tables=$($T -d "$d" -F '|' -c "select count(*), count(*) filter (where srsubstate = 'r') from pg_subscription_rel" </dev/null)
  errors=$($T -d "$d" -c "select coalesce(sum(st.apply_error_count + st.sync_error_count), 0) from pg_stat_subscription_stats st join pg_subscription s on s.oid = st.subid where s.$here" </dev/null)
  src=$($T -d "$d" -c "select subconninfo from pg_subscription where subname = 'innos_import' and $here" </dev/null)
  far=$(PGCONNECT_TIMEOUT=5 psql "$src" -AtXq -F '|' -c "select current_database(), (select coalesce(pg_wal_lsn_diff(pg_current_wal_lsn(), confirmed_flush_lsn)::bigint::text, '') from pg_replication_slots where slot_name = '$slot'), current_setting('default_transaction_read_only')" </dev/null 2>/dev/null || echo '||')
  echo "import|$d|$enabled|$tables|$errors|$far"
done
"#;

const CUTOVER: &str = r#"[ "$($T -d "{D}" -c "select count(*) filter (where srsubstate <> 'r') from pg_subscription_rel")" = 0 ] || fail still_copying
s -c 'select 1' >/dev/null 2>"$tmp/err" || fail unreachable "$(tail -1 "$tmp/err")"
printf '%s\n' "select format('alter database %I set default_transaction_read_only = on', current_database())" '\gexec' | sx
s -c "select count(pg_terminate_backend(pid)) from pg_stat_activity where datname = current_database() and pid <> pg_backend_pid() and backend_type = 'client backend'" >/dev/null
mark=$(s -c "select pg_logical_emit_message(false, 'innos-import', 'cutover')")
i=0
until [ "$(s -c "select coalesce(bool_and(confirmed_flush_lsn >= '$mark'), false) from pg_replication_slots where slot_name = '$slot'")" = t ]; do
  i=$((i + 1)); [ $i -lt 120 ] || fail behind
  sleep 1
done
count=$(s -c "select coalesce(string_agg(format('select %L, count(*) from %I.%I', format('%I.%I', schemaname, tablename), schemaname, tablename), ' union all ' order by schemaname, tablename), 'select 1 where false') from pg_publication_tables where pubname = 'innos_import'")
printf '%s\n' "$count" | sx | sort >"$tmp/there"
printf '%s\n' "$count" | $T -d "{D}" | sort >"$tmp/here"
diff "$tmp/there" "$tmp/here" >"$tmp/diff" || fail counts_differ "$(grep '^[<>]' "$tmp/diff" | head -6 | tr '\n' ' ')"
s -c "select format('select setval(%L, %s, %L);', format('%I.%I', schemaname, sequencename), coalesce(last_value, start_value), last_value is not null) from pg_sequences where schemaname !~ '^pg_'" >"$tmp/sequences.sql"
$T -d "{D}" -f "$tmp/sequences.sql" >/dev/null
$T -d "{D}" -c "select format('refresh materialized view %I.%I;', schemaname, matviewname) from pg_matviews" >"$tmp/views.sql"
$T -d "{D}" -f "$tmp/views.sql" >/dev/null
$T -d "{D}" -c "alter subscription innos_import disable"
$T -d "{D}" -c "drop subscription innos_import"
s -c "drop publication if exists innos_import"
echo "done $(wc -l <"$tmp/here")"
"#;

const ABORT: &str = r#"s -c 'select 1' >/dev/null 2>"$tmp/err" || fail unreachable "$(tail -1 "$tmp/err")"
$T -d "{D}" -c "alter subscription innos_import disable"
$T -d "{D}" -c "alter subscription innos_import set (slot_name = none)"
$T -d "{D}" -c "drop subscription innos_import"
i=0
while [ -n "$(s -c "select 1 from pg_replication_slots where slot_name = '$slot'")" ]; do
  s -c "select pg_terminate_backend(active_pid) from pg_replication_slots where slot_name = '$slot' and active" >/dev/null
  s -c "select pg_drop_replication_slot(slot_name) from pg_replication_slots where slot_name = '$slot' and not active" >/dev/null 2>&1 || true
  i=$((i + 1)); [ $i -lt 20 ] || fail slot_busy
  sleep 1
done
s -c "drop publication if exists innos_import"
printf '%s\n' "select format('alter database %I reset default_transaction_read_only', current_database())" '\gexec' | sx
echo aborted
"#;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Import {
    pub database: String,
    pub source: Option<String>,
    pub running: bool,
    pub tables: u64,
    pub copied: u64,
    pub errors: u64,
    pub behind_bytes: Option<u64>,
    pub source_frozen: bool,
}

pub fn slot(inside: &str) -> String {
    let mut slot: String = format!("innos_{inside}")
        .chars()
        .map(|c| match c {
            'a'..='z' | '0'..='9' | '_' => c,
            'A'..='Z' => c.to_ascii_lowercase(),
            _ => '_',
        })
        .collect();
    slot.truncate(63);
    slot
}

fn fill(body: &str, inside: &str) -> String {
    body.replace("{HANDOVER}", HANDOVER)
        .replace("{SLOT}", &slot(inside))
        .replace("{D}", inside)
}

pub fn start_script(inside: &str, full_identity: bool) -> String {
    let body = START.replace("{FULL}", if full_identity { "yes" } else { "no" });
    format!("{PRELUDE}{SOURCE}{}", fill(&body, inside))
}

pub fn status_script() -> String {
    format!("{PRELUDE}{STATUS}")
}

pub fn cutover_script(inside: &str) -> String {
    format!(
        "{PRELUDE}{SOURCE}{}{}",
        fill(SUBSCRIBED, inside),
        fill(CUTOVER, inside)
    )
}

pub fn abort_script(inside: &str) -> String {
    format!(
        "{PRELUDE}{SOURCE}{}{}",
        fill(SUBSCRIBED, inside),
        fill(ABORT, inside)
    )
}

pub fn parse_status(output: &str) -> Vec<Import> {
    output
        .lines()
        .filter_map(|line| {
            let cells: Vec<&str> = line.strip_prefix("import|")?.split('|').collect();
            let [
                database,
                enabled,
                tables,
                copied,
                errors,
                source,
                behind,
                frozen,
            ] = cells[..]
            else {
                return None;
            };
            Some(Import {
                database: database.to_owned(),
                source: Some(source.to_owned()).filter(|s| !s.is_empty()),
                running: enabled == "t",
                tables: tables.parse().unwrap_or(0),
                copied: copied.parse().unwrap_or(0),
                errors: errors.parse().unwrap_or(0),
                behind_bytes: behind.parse::<i64>().ok().map(|b| b.max(0) as u64),
                source_frozen: frozen == "on",
            })
        })
        .collect()
}

pub fn failure(output: &str) -> Option<(String, String)> {
    let line = output
        .lines()
        .rev()
        .find_map(|line| line.trim().strip_prefix("innos-import: "))?;
    let (code, detail) = line.split_once(' ').unwrap_or((line, ""));
    Some((code.to_owned(), detail.trim().to_owned()))
}

pub fn error(code: &str, detail: String) -> AppError {
    const CODES: [(&str, &str, StatusCode); 15] = [
        ("unreachable", "source_unreachable", StatusCode::BAD_GATEWAY),
        ("newer_source", "source_is_newer", StatusCode::CONFLICT),
        (
            "not_superuser",
            "source_not_superuser",
            StatusCode::CONFLICT,
        ),
        ("wal_level", "source_wal_level", StatusCode::CONFLICT),
        ("not_empty", "database_not_empty", StatusCode::CONFLICT),
        ("keyless", "tables_without_keys", StatusCode::CONFLICT),
        (
            "missing_extension",
            "missing_extension",
            StatusCode::CONFLICT,
        ),
        ("dump_failed", "schema_dump_failed", StatusCode::BAD_GATEWAY),
        (
            "schema_failed",
            "schema_restore_failed",
            StatusCode::CONFLICT,
        ),
        (
            "subscribe_failed",
            "subscribe_failed",
            StatusCode::BAD_GATEWAY,
        ),
        ("no_import", "no_import", StatusCode::NOT_FOUND),
        ("still_copying", "still_copying", StatusCode::CONFLICT),
        ("behind", "import_behind", StatusCode::GATEWAY_TIMEOUT),
        ("counts_differ", "counts_differ", StatusCode::CONFLICT),
        ("slot_busy", "source_slot_busy", StatusCode::CONFLICT),
    ];
    let (code, status) = CODES.iter().find(|(raw, _, _)| *raw == code).map_or(
        ("import_failed", StatusCode::BAD_GATEWAY),
        |(_, code, status)| (*code, *status),
    );
    AppError::Failed {
        status,
        code,
        detail,
        shown: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_are_valid_replication_slot_names() {
        assert_eq!(slot("Shop-2"), "innos_shop_2");
        assert_eq!(slot(&"a".repeat(80)).len(), 63);
    }

    #[test]
    fn scripts_name_only_the_database_they_import() {
        let script = start_script("shop", false);
        assert!(script.contains("CREATE DATABASE %I OWNER %I', 'shop', 'shop'"));
        assert!(script.contains("slot_name = 'innos_shop'"));
        assert!(script.contains("[ \"no\" = yes ]"));
        assert!(!script.contains("{D}") && !script.contains("{HANDOVER}"));
        assert!(start_script("shop", true).contains("[ \"yes\" = yes ]"));
        assert!(!cutover_script("shop").contains("{D}"));
        assert!(!abort_script("shop").contains("{SLOT}"));
    }

    #[test]
    fn reads_import_progress_and_failures() {
        let out = "import|shop|t|12|12|0|shop|1024|on\nimport|wiki|t|3|1|2|||\nnoise\n";
        let imports = parse_status(out);
        assert_eq!(imports.len(), 2);
        assert_eq!(imports[0].behind_bytes, Some(1024));
        assert!(imports[0].source_frozen);
        assert_eq!(imports[1].copied, 1);
        assert_eq!(imports[1].source, None);
        assert_eq!(imports[1].behind_bytes, None);
        assert_eq!(
            failure("x\ninnos-import: keyless public.events public.audit\n"),
            Some(("keyless".into(), "public.events public.audit".into()))
        );
        assert_eq!(failure("started\n"), None);
    }
}
