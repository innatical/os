use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub mod accounts;
pub mod import;
pub mod tls;

pub const LABEL: &str = "innos.database";
pub const SERVICE: &str = "db";
pub const SCRATCH: &str = "/innos-backup";
pub const ARCHIVE: &str = "/var/lib/postgresql/archive";
pub const ADMIN: &str = "app";
pub const SLOT_KEEP_MB: u32 = 4096;
pub const REDIS_FENCE: std::time::Duration = std::time::Duration::from_secs(30);
/// With -c and -f, zstd passes files that aren't compressed through, like logs saved before compression.
const UNPACK: &str = "zstd -dqcf";
const MIN_MEMORY: u64 = 128 * 1024 * 1024;
const QUANTUM_SAFE: &str = "X25519MLKEM768:X25519:prime256v1";
pub const WAL_SEGMENT: usize = 16 * 1024 * 1024;
pub const READS: &str = "-read";
const READS_BEHIND: u32 = 30;
pub const RESERVED: &[&str] = &[
    "app",
    "postgres",
    "template0",
    "template1",
    "root",
    "mysql",
    "sys",
    "information-schema",
    "performance-schema",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Postgres,
    Mysql,
    Redis,
}

struct Release {
    engine: Engine,
    major: &'static str,
    image: &'static str,
}

const RELEASES: &[Release] = &[
    Release {
        engine: Engine::Postgres,
        major: "17",
        image: "postgres:17.12-trixie@sha256:97fb53376be3e4fb1a8a61421daa69dcc3bf2fa39bda3259f5245f9a455af1a9",
    },
    Release {
        engine: Engine::Postgres,
        major: "18",
        image: "postgres:18.7-trixie@sha256:64c8b0d31e4ab6ea665e8426ea406a94bf52de3c05b3a4a8bf713704eefa9328",
    },
    Release {
        engine: Engine::Postgres,
        major: "19",
        image: "postgres:19.0-trixie@sha256:4ea94de574c17f0372722806c949757050fbb1cd7648410fe45d6bba275cc00e",
    },
    Release {
        engine: Engine::Mysql,
        major: "8.4",
        image: "mysql:8.4.13@sha256:dda33f32f0a2dce4cdbf3ffc3ea4db2a99d8f3fa4f22ad41986995f5b9fa46e5",
    },
    Release {
        engine: Engine::Mysql,
        major: "9.7",
        image: "mysql:9.7.4@sha256:c9a3824e69ce61f18b2573ec26639904bd83e772e922439523729983d0d12330",
    },
    Release {
        engine: Engine::Redis,
        major: "8",
        image: "redis:8.12.1-alpine3.23@sha256:87c61606a75b9881ae72965b6c1e3a6d676294877cad108035812c34b06b7434",
    },
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Database {
    pub engine: Engine,
    pub version: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Limits {
    pub memory: Option<u64>,
    pub cpus: Option<f64>,
}

impl Limits {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub fn problem(&self) -> Option<&'static str> {
        if self.memory.is_some_and(|m| m < MIN_MEMORY) {
            return Some("Give it at least 128m of memory.");
        }
        self.cpus
            .is_some_and(|c| !(0.01..=512.0).contains(&c))
            .then_some("Set cpus between 0.01 and 512.")
    }
}

impl Engine {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "postgres" | "postgresql" => Some(Self::Postgres),
            "mysql" => Some(Self::Mysql),
            "redis" => Some(Self::Redis),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Postgres => "postgres",
            Self::Mysql => "mysql",
            Self::Redis => "redis",
        }
    }

    pub fn default_version(self) -> &'static str {
        match self {
            Self::Postgres => "18",
            Self::Mysql => "8.4",
            Self::Redis => "8",
        }
    }

    pub fn versions(self) -> Vec<&'static str> {
        RELEASES
            .iter()
            .filter(|r| r.engine == self)
            .map(|r| r.major)
            .collect()
    }

    pub fn port(self) -> u16 {
        match self {
            Self::Postgres => 5432,
            Self::Mysql => 3306,
            Self::Redis => 6379,
        }
    }

    pub fn secrets(self) -> Vec<String> {
        match self {
            Self::Mysql => vec!["PASSWORD".into(), "ROOT_PASSWORD".into()],
            _ => vec!["PASSWORD".into()],
        }
    }
}

impl Database {
    pub fn image(&self) -> Option<&'static str> {
        RELEASES
            .iter()
            .find(|r| r.engine == self.engine && r.major == self.version)
            .map(|r| r.image)
    }

    pub fn compose(&self) -> String {
        self.compose_with(&BTreeMap::new(), false, &Limits::default())
    }

    pub fn compose_with(
        &self,
        settings: &BTreeMap<String, String>,
        tls: bool,
        limits: &Limits,
    ) -> String {
        let tls = tls && self.engine == Engine::Postgres;
        let mut tuned: String = settings
            .iter()
            .map(|(key, value)| format!(", \"-c\", \"{key}={value}\""))
            .collect();
        let (mut tls_env, mut tls_start) = (String::new(), String::new());
        if tls {
            let dir = tls::DIR;
            tuned.push_str(&format!(
                ", \"-c\", \"ssl=on\", \"-c\", \"ssl_cert_file={dir}/server.crt\", \"-c\", \"ssl_key_file={dir}/server.key\""
            ));
            if self.version != "17" {
                tuned.push_str(&format!(", \"-c\", \"ssl_groups={QUANTUM_SAFE}\""));
            }
            tls_env = format!(
                "      {cert}: ${{{cert}}}\n      {key}: ${{{key}}}\n",
                cert = tls::CERT,
                key = tls::KEY
            );
            tls_start = format!(
                "    entrypoint: ['sh', '-c', 'mkdir -p {dir} && (umask 077 && echo \"$${cert}\" > {dir}/server.crt && echo \"$${key}\" > {dir}/server.key) && chown -R postgres:postgres {dir} && chmod 700 {dir} && unset {cert} {key} && exec docker-entrypoint.sh \"$$@\"', 'innos-tls']\n",
                cert = tls::CERT,
                key = tls::KEY
            );
        }
        let mut limited = String::new();
        if let Some(bytes) = limits.memory {
            limited.push_str(&format!("    mem_limit: {bytes}\n"));
        }
        if let Some(cpus) = limits.cpus {
            limited.push_str(&format!("    cpus: {cpus}\n"));
        }
        let image = self.image().unwrap_or_default();
        let label = format!("{}:{}", self.engine.name(), self.version);
        let part = match self.engine {
            Engine::Postgres => format!(
                r#"    environment:
      POSTGRES_USER: {ADMIN}
      POSTGRES_DB: {ADMIN}
      POSTGRES_PASSWORD: ${{PASSWORD}}
      POSTGRES_INITDB_ARGS: --data-checksums
      PGDATA: /var/lib/postgresql/{major}/docker
{tls_env}{tls_start}    volumes:
      - data:/var/lib/postgresql
      - backup:{SCRATCH}
    command: ["postgres", "-c", "wal_keep_size=1024", "-c", "max_slot_wal_keep_size={SLOT_KEEP_MB}", "-c", "max_wal_senders=10", "-c", "hot_standby=on", "-c", "archive_mode=always", "-c", "archive_command={archive}", "-c", "archive_timeout=60"{tuned}]
    shm_size: 256m
    stop_grace_period: 1m
    healthcheck:
      test: ["CMD", "pg_isready", "-U", "app", "-d", "app", "-h", "127.0.0.1"]
"#,
                major = self.version,
                archive = archive_command(),
            ),
            Engine::Mysql => format!(
                r#"    command: ["--plugin-load-add=mysql_clone.so", "--gtid-mode=ON", "--enforce-gtid-consistency=ON"]
    environment:
      MYSQL_ROOT_PASSWORD: ${{ROOT_PASSWORD}}
      MYSQL_DATABASE: {ADMIN}
      MYSQL_USER: {ADMIN}
      MYSQL_PASSWORD: ${{PASSWORD}}
    volumes:
      - data:/var/lib/mysql
      - backup:{SCRATCH}
    stop_grace_period: 1m
    healthcheck:
      test: ["CMD-SHELL", "mysqladmin ping -h 127.0.0.1 -uroot -p\"$$MYSQL_ROOT_PASSWORD\" --silent"]
"#
            ),
            Engine::Redis => format!(
                r#"    command: ["redis-server", "--requirepass", "${{PASSWORD}}", "--masterauth", "${{PASSWORD}}", "--appendonly", "yes", "--appendfsync", "everysec", "--dir", "/data"]
    environment:
      REDISCLI_AUTH: ${{PASSWORD}}
    volumes:
      - data:/data
      - backup:{SCRATCH}
    healthcheck:
      test: ["CMD", "redis-cli", "ping"]
"#
            ),
        };
        format!(
            r#"services:
  {SERVICE}:
    image: {image}
    restart: unless-stopped
{limited}    expose: ["{port}"]
    labels:
      {LABEL}: "{label}"
{part}      interval: 5s
      timeout: 3s
      retries: 20
      start_period: 2m
volumes:
  data:
  backup:
"#,
            port = self.engine.port(),
        )
    }

    pub fn dump_script(&self) -> String {
        let now = format!("{SCRATCH}/now");
        match self.engine {
            Engine::Postgres => format!(
                "rm -rf {now} && mkdir -p {now}/{major} && chown -R postgres:postgres {now} && \
                 gosu postgres pg_basebackup -h /var/run/postgresql -U app -D {now}/{major}/docker -X fetch -c fast && \
                 gosu postgres pg_verifybackup -q {now}/{major}/docker",
                major = self.version,
            ),
            Engine::Mysql => format!(
                "rm -rf {now} && chown mysql:mysql {SCRATCH} && \
                 mysql -uroot -p\"$MYSQL_ROOT_PASSWORD\" -e \"CLONE LOCAL DATA DIRECTORY = '{now}'\""
            ),
            Engine::Redis => format!(
                "rm -rf {now} && mkdir -p {now}/appendonlydir && \
                 redis-cli --rdb {now}/appendonlydir/appendonly.aof.1.base.rdb >/dev/null && \
                 printf 'file appendonly.aof.1.base.rdb seq 1 type b\\n' > {now}/appendonlydir/appendonly.aof.manifest"
            ),
        }
    }

    pub fn prune_archive_script(
        &self,
        keep_days: u8,
        listing: &str,
        now: u64,
        sent: Option<&dyn Fn(&str) -> bool>,
    ) -> Option<String> {
        if self.engine != Engine::Postgres {
            return None;
        }
        let keep = (u64::from(keep_days) + 1) * 24 * 60 * 60;
        let old: Vec<&str> = listing
            .lines()
            .filter_map(|line| line.split_once(' '))
            .filter(|(_, at)| at.trim().parse::<u64>().is_ok_and(|at| now.saturating_sub(at) > keep))
            .map(|(file, _)| file)
            .filter(|file| !file.is_empty() && !file.ends_with(".history") && file.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.'))
            .filter(|file| sent.is_none_or(|sent| sent(file)))
            .collect();
        (!old.is_empty()).then(|| format!("cd {ARCHIVE} && rm -f -- {}", old.join(" ")))
    }

    pub fn labelled(compose: &str) -> Option<(Engine, String)> {
        let prefix = format!("{LABEL}: ");
        let label = compose
            .lines()
            .map(|line| line.trim().trim_end_matches(',').replace('"', ""))
            .find_map(|line| line.strip_prefix(prefix.as_str()).map(str::to_owned))?;
        let (engine, version) = label.split_once(':')?;
        Some((Engine::parse(engine)?, version.to_owned()))
    }

    pub fn change_refused(from: &str, to: &str) -> Option<String> {
        let (was, had) = Self::labelled(from)?;
        let Some((engine, version)) = Self::labelled(to) else {
            return Some(format!(
                "This service holds a {} database. Remove it and make a new one instead of replacing it.",
                was.name()
            ));
        };
        if engine != was {
            return Some(format!(
                "This database runs {}, so it can't become {}. Make a new database instead.",
                was.name(),
                engine.name()
            ));
        }
        (engine == Engine::Postgres && version != had).then(|| {
            format!(
                "This database's files are Postgres {had}, and Postgres {version} can't open them. Set version = \"{had}\" to keep it, or move the data with a dump and restore."
            )
        })
    }

    pub fn from_label(label: &str) -> Option<Self> {
        let (engine, version) = label.split_once(':')?;
        let database = Self {
            engine: Engine::parse(engine)?,
            version: version.to_owned(),
        };
        database.image().map(|_| database)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Inside {
    pub name: String,
    pub size: u64,
    pub owner: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Stats {
    pub size: u64,
    pub connections: u64,
    pub max_connections: Option<u64>,
    pub operations: u64,
    pub hits: u64,
    pub misses: u64,
    pub memory: Option<u64>,
    pub max_memory: Option<u64>,
    pub keys: Option<u64>,
    pub inside: Vec<Inside>,
    pub standby: bool,
    pub following: bool,
    pub lag: Option<f64>,
    pub standbys: u64,
    pub position: Option<u64>,
    pub fenced: bool,
    pub archive_failing: bool,
    pub slot: Option<String>,
    pub synchronous: bool,
    pub generation: Option<u64>,
}

const EMPTY_SIZE: u64 = 10 << 20;

impl Stats {
    pub fn untouched(&self) -> bool {
        self.keys.unwrap_or(0) == 0
            && self.inside.iter().all(|i| {
                matches!(i.name.as_str(), ADMIN | "postgres") && i.size < EMPTY_SIZE
            })
    }
}

const MYSQL: &str = "mysql -uroot -p\"$MYSQL_ROOT_PASSWORD\" -N -B 2>/dev/null";
const MYSQL_ROOT: &str = r#"root=$(printf '%s' "$MYSQL_ROOT_PASSWORD" | sed 's/\\/\\\\/g; s/'"'"'/&&/g'); "#;
const PSQL: &str = "psql -U app -d app -h /var/run/postgresql -AtX -F '|'";

impl Database {
    pub fn stats_script(&self) -> String {
        match self.engine {
            Engine::Postgres => format!(
                "{PSQL} -c \"select (select sum(pg_database_size(datname)) from pg_database), \
                 (select count(*) from pg_stat_activity where backend_type = 'client backend'), \
                 current_setting('max_connections'), \
                 (select sum(xact_commit + xact_rollback) from pg_stat_database), \
                 (select sum(blks_hit) from pg_stat_database), (select sum(blks_read) from pg_stat_database)\" \
                 -c \"select datname, pg_database_size(datname), pg_get_userbyid(datdba) from pg_database \
                 where not datistemplate order by 1\" \
                 -c \"select pg_is_in_recovery(), coalesce((select status from pg_stat_wal_receiver limit 1), ''), \
                 case when not pg_is_in_recovery() or pg_last_wal_receive_lsn() = pg_last_wal_replay_lsn() then 0 \
                 else coalesce(extract(epoch from now() - pg_last_xact_replay_timestamp()), 0) end, \
                 (select count(*) from pg_stat_replication), \
                 pg_wal_lsn_diff(case when pg_is_in_recovery() then greatest(coalesce(pg_last_wal_receive_lsn(), '0/0'), \
                 coalesce(pg_last_wal_replay_lsn(), '0/0')) else pg_current_wal_lsn() end, '0/0')::bigint, \
                 not pg_is_in_recovery() and current_setting('default_transaction_read_only') = 'on', \
                 (select coalesce(last_failed_time > coalesce(last_archived_time, 'epoch'), false) from pg_stat_archiver), \
                 current_setting('primary_slot_name'), \
                 current_setting('synchronous_standby_names') <> ''\""
            ),
            Engine::Mysql => {
                let status = |name: &str| {
                    format!(
                        "select variable_value from performance_schema.global_status where variable_name = '{name}';"
                    )
                };
                format!(
                    "{MYSQL} -e \"select ifnull(sum(data_length + index_length), 0) from information_schema.tables; \
                     {} select @@max_connections; {} {} {} \
                     select s.schema_name, ifnull(sum(t.data_length + t.index_length), 0) \
                     from information_schema.schemata s left join information_schema.tables t on t.table_schema = s.schema_name \
                     where s.schema_name not in ('mysql', 'sys', 'performance_schema', 'information_schema') \
                     group by s.schema_name order by 1; \
                     select concat('role|', @@super_read_only, '|', \
                     ifnull((select service_state from performance_schema.replication_connection_status limit 1), ''), '|', \
                     (select count(*) from information_schema.processlist where command like 'Binlog Dump%'));\"",
                    status("Threads_connected"),
                    status("Questions"),
                    status("Innodb_buffer_pool_read_requests"),
                    status("Innodb_buffer_pool_reads"),
                )
            }
            Engine::Redis => "redis-cli info".into(),
        }
    }

    pub fn follows_script(&self) -> Option<String> {
        (self.engine == Engine::Postgres).then(|| {
            format!(
                "{PSQL} -c \"select pg_is_in_recovery() \
                 and exists (select from pg_stat_wal_receiver where status = 'streaming') \
                 and (pg_last_wal_receive_lsn() = pg_last_wal_replay_lsn() \
                 or coalesce(now() - pg_last_xact_replay_timestamp() < interval '{READS_BEHIND} seconds', false))\""
            )
        })
    }

    pub fn parse_stats(&self, output: &str) -> Option<Stats> {
        let lines: Vec<&str> = output
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        let number = |text: &str| text.trim().parse::<u64>().ok();
        match self.engine {
            Engine::Postgres => {
                let role: Vec<&str> = lines.last()?.split('|').collect();
                let (role, synchronous) = match role.as_slice() {
                    [rest @ .., synchronous] if rest.len() == 8 => (rest, *synchronous == "t"),
                    rest => (rest, false),
                };
                let [standby, receiver, lag, standbys, position, fenced, archive_failing, slot] = role
                else {
                    return None;
                };
                let lines = &lines[..lines.len() - 1];
                let first: Vec<&str> = lines.first()?.split('|').collect();
                let [size, connections, max, operations, hits, misses] = first.as_slice() else {
                    return None;
                };
                let inside = lines[1..]
                    .iter()
                    .filter_map(|line| {
                        let mut parts = line.split('|');
                        Some(Inside {
                            name: parts.next()?.to_owned(),
                            size: number(parts.next()?)?,
                            owner: parts.next().map(str::to_owned),
                        })
                    })
                    .collect();
                Some(Stats {
                    size: number(size)?,
                    connections: number(connections)?,
                    max_connections: number(max),
                    operations: number(operations).unwrap_or(0),
                    hits: number(hits).unwrap_or(0),
                    misses: number(misses).unwrap_or(0),
                    inside,
                    standby: *standby == "t",
                    following: *receiver == "streaming",
                    lag: (*standby == "t").then(|| lag.parse().ok()).flatten(),
                    standbys: number(standbys).unwrap_or(0),
                    position: number(position),
                    fenced: *fenced == "t",
                    archive_failing: *archive_failing == "t",
                    slot: (!slot.is_empty()).then(|| (*slot).to_owned()),
                    synchronous,
                    ..Stats::default()
                })
            }
            Engine::Mysql => {
                let role: Vec<&str> = lines.last()?.strip_prefix("role|")?.split('|').collect();
                let [read_only, receiver, standbys] = role.as_slice() else {
                    return None;
                };
                let lines = &lines[..lines.len() - 1];
                if lines.len() < 6 {
                    return None;
                }
                let requests = number(lines[4]).unwrap_or(0);
                let reads = number(lines[5]).unwrap_or(0);
                let inside = lines[6..]
                    .iter()
                    .filter_map(|line| {
                        let (name, size) = line.split_once('\t')?;
                        Some(Inside {
                            name: name.to_owned(),
                            size: number(size)?,
                            owner: None,
                        })
                    })
                    .collect();
                Some(Stats {
                    size: number(lines[0])?,
                    connections: number(lines[1])?,
                    max_connections: number(lines[2]),
                    operations: number(lines[3]).unwrap_or(0),
                    hits: requests.saturating_sub(reads),
                    misses: reads,
                    inside,
                    standby: *read_only == "1",
                    following: *receiver == "ON",
                    fenced: *read_only == "1" && receiver.is_empty(),
                    lag: None,
                    standbys: number(standbys).unwrap_or(0),
                    ..Stats::default()
                })
            }
            Engine::Redis => {
                let info: BTreeMap<&str, &str> =
                    lines.iter().filter_map(|l| l.split_once(':')).collect();
                let keys = info
                    .iter()
                    .filter(|(k, _)| {
                        k.starts_with("db") && k[2..].bytes().all(|b| b.is_ascii_digit())
                    })
                    .filter_map(|(_, v)| {
                        v.split(',')
                            .find_map(|part| part.strip_prefix("keys="))
                            .and_then(number)
                    })
                    .sum();
                let memory = info.get("used_memory").and_then(|v| number(v));
                let standby = info.get("role") == Some(&"slave");
                let offset = if standby { "slave_repl_offset" } else { "master_repl_offset" };
                Some(Stats {
                    size: memory?,
                    connections: info.get("connected_clients").and_then(|v| number(v))?,
                    max_connections: info.get("maxclients").and_then(|v| number(v)),
                    operations: info
                        .get("total_commands_processed")
                        .and_then(|v| number(v))
                        .unwrap_or(0),
                    hits: info
                        .get("keyspace_hits")
                        .and_then(|v| number(v))
                        .unwrap_or(0),
                    misses: info
                        .get("keyspace_misses")
                        .and_then(|v| number(v))
                        .unwrap_or(0),
                    memory,
                    max_memory: info
                        .get("maxmemory")
                        .and_then(|v| number(v))
                        .filter(|m| *m > 0),
                    keys: Some(keys),
                    inside: Vec::new(),
                    standby,
                    following: info.get("master_link_status") == Some(&"up"),
                    lag: None,
                    standbys: info
                        .get("connected_slaves")
                        .and_then(|v| number(v))
                        .unwrap_or(0),
                    position: info.get(offset).and_then(|v| number(v)),
                    ..Stats::default()
                })
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Admin {
    pub engine: Engine,
    password: String,
    root: String,
}

impl Admin {
    pub fn of(compose: &str) -> Option<Self> {
        let config: serde_json::Value = serde_json::from_str(compose).ok()?;
        let part = &config["services"][SERVICE];
        let engine = Database::from_label(part["labels"][LABEL].as_str()?)?.engine;
        let value = |key: &str| {
            part["environment"][key]
                .as_str()
                .map(|v| v.replace("$$", "$"))
        };
        let (password, root) = match engine {
            Engine::Postgres => (value("POSTGRES_PASSWORD")?, String::new()),
            Engine::Mysql => (value("MYSQL_PASSWORD")?, value("MYSQL_ROOT_PASSWORD")?),
            Engine::Redis => return None,
        };
        Some(Self { engine, password, root })
    }

    pub fn change(&self, to: &Self) -> (String, String) {
        let quoted = |text: &str| text.replace('\'', "''");
        match self.engine {
            Engine::Mysql => {
                let quoted = |text: &str| quoted(&text.replace('\\', "\\\\"));
                let mut sql = String::new();
                let mut set = |user: &str, host: &str, had: &str, password: &str| {
                    if had != password {
                        sql.push_str(&format!(
                            "ALTER USER '{user}'@'{host}' IDENTIFIED BY '{}' RETAIN CURRENT PASSWORD;\n",
                            quoted(password)
                        ));
                    }
                };
                set(ADMIN, "%", &self.password, &to.password);
                set("root", "%", &self.root, &to.root);
                set("root", "localhost", &self.root, &to.root);
                (
                    format!(
                        "IFS= read -r had; IFS= read -r want; n=0; while :; do \
                         MYSQL_ROOT_PASSWORD=\"$want\"; {MYSQL} -e 'select 1' >/dev/null && exit 0; \
                         MYSQL_ROOT_PASSWORD=\"$had\"; {MYSQL} -e 'select 1' >/dev/null && break; \
                         n=$((n+1)); [ $n -lt 60 ] || {{ echo \"the database refused its password\"; exit 1; }}; sleep 1; done; \
                         standby=$({MYSQL} -e 'select @@super_read_only'); \
                         {{ [ \"$standby\" = 1 ] && echo 'SET GLOBAL super_read_only = OFF; SET sql_log_bin = 0;'; cat; \
                         [ \"$standby\" = 1 ] && echo 'SET GLOBAL super_read_only = ON;'; }} | {MYSQL}"
                    ),
                    format!("{}\n{}\n{sql}", self.root, to.root),
                )
            }
            _ => (
                format!(
                    "[ \"$({PSQL} -c 'select pg_is_in_recovery()')\" = f ] || exit 0; \
                     PGOPTIONS='-c default_transaction_read_only=off -c synchronous_commit=local' {PSQL} -q -v ON_ERROR_STOP=1"
                ),
                format!("ALTER ROLE {ADMIN} WITH PASSWORD '{}';\n", quoted(&to.password)),
            ),
        }
    }

    pub fn forget_old(&self) -> Option<String> {
        (self.engine == Engine::Mysql).then(|| {
            format!(
                "[ \"$({MYSQL} -e 'select @@super_read_only')\" = 1 ] && exit 0; \
                 {MYSQL} -e \"ALTER USER '{ADMIN}'@'%' DISCARD OLD PASSWORD; ALTER USER 'root'@'%' DISCARD OLD PASSWORD; \
                 ALTER USER 'root'@'localhost' DISCARD OLD PASSWORD;\""
            )
        })
    }
}

pub enum Seed {
    Running(String),
    Stopped(String),
    Restarting { first: String, then: String },
}

impl Database {
    pub fn prepare_script(&self, standbys: &[u64]) -> Option<String> {
        if self.engine != Engine::Postgres {
            return None;
        }
        let wanted: Vec<String> = standbys.iter().map(|id| format!("'{}'", slot(*id))).collect();
        let mut sql: Vec<String> = wanted
            .iter()
            .map(|name| {
                format!(
                    "select pg_create_physical_replication_slot({name}, true) \
                     where not exists (select from pg_replication_slots where slot_name = {name})"
                )
            })
            .collect();
        if !wanted.is_empty() {
            sql.push(format!(
                "select pg_drop_replication_slot(slot_name) from pg_replication_slots \
                 where slot_name like 'innos\\_%' and not active and slot_name not in ({})",
                wanted.join(", ")
            ));
        }
        let slots: String = sql.iter().map(|q| format!(" -c \"{q}\"")).collect();
        Some(format!(
            "sed -i 's/^host replication all all scram-sha-256$/host replication {ADMIN} all scram-sha-256/' \"$PGDATA/pg_hba.conf\"; \
             grep -q '^host replication {ADMIN} all scram-sha-256' \"$PGDATA/pg_hba.conf\" || \
             echo 'host replication {ADMIN} all scram-sha-256' >> \"$PGDATA/pg_hba.conf\"; \
             {PSQL} -c 'select pg_reload_conf()'{slots} >/dev/null"
        ))
    }

    pub fn use_slot_script(&self, server_id: u64) -> Option<String> {
        (self.engine == Engine::Postgres).then(|| {
            format!(
                "[ \"$({PSQL} -c 'select pg_is_in_recovery()')\" = t ] || exit 1; \
                 {PSQL} -c \"alter system set primary_slot_name = '{}'\" -c 'select pg_reload_conf()' >/dev/null",
                slot(server_id)
            )
        })
    }

    pub fn fence_lapses(&self) -> bool {
        self.engine == Engine::Redis
    }

    pub fn fence_script(&self, first: bool) -> Option<String> {
        match self.engine {
            Engine::Postgres => Some(format!(
                "[ \"$({PSQL} -c 'select pg_is_in_recovery()')\" = f ] || exit 0; \
                 {PSQL} -c 'alter system set default_transaction_read_only = on' -c 'select pg_reload_conf()' \
                 -c \"select pg_terminate_backend(pid) from pg_stat_activity where backend_type = 'client backend' and pid <> pg_backend_pid()\" >/dev/null"
            )),
            Engine::Mysql => Some(format!(
                "{MYSQL} -e 'SET PERSIST read_only = ON; SET PERSIST super_read_only = ON;'"
            )),
            Engine::Redis => {
                let kill = if first {
                    " && redis-cli CLIENT KILL TYPE normal >/dev/null"
                } else {
                    ""
                };
                Some(format!(
                    "[ \"$(redis-cli ROLE | head -1)\" = master ] || exit 0; \
                     redis-cli CLIENT PAUSE {} WRITE >/dev/null{kill}",
                    REDIS_FENCE.as_millis()
                ))
            }
        }
    }

    pub fn check_script(&self) -> Option<String> {
        let now = format!("{SCRATCH}/now");
        match self.engine {
            Engine::Postgres => Some(format!(
                "d={now}/{major}/docker; s=/tmp/innos-check; rm -rf $s && mkdir -p $s && chown postgres:postgres $s && \
                 gosu postgres pg_ctl -D $d -s -w -t 900 -l $s/log -o \"-c port=5499 -c listen_addresses='' -c unix_socket_directories=$s \
                 -c archive_mode=off -c shared_buffers=32MB -c hot_standby=on \
                 -c primary_conninfo='' -c primary_slot_name='' -c default_transaction_read_only=on\" start || {{ cat $s/log >&2; rm -rf $s; exit 1; }}; \
                 ok=$(gosu postgres psql -h $s -p 5499 -U {ADMIN} -d {ADMIN} -AtXc 'select count(*) from pg_class' 2>&1); \
                 gosu postgres pg_ctl -D $d -s -m immediate stop; rm -rf $s; \
                 case \"$ok\" in ''|*[!0-9]*) echo \"$ok\" >&2; exit 1;; esac",
                major = self.version,
            )),
            Engine::Redis => Some(format!(
                "redis-check-rdb {now}/appendonlydir/appendonly.aof.1.base.rdb >/dev/null"
            )),
            Engine::Mysql => None,
        }
    }

    pub fn ready_script(&self) -> String {
        match self.engine {
            Engine::Postgres => format!("{PSQL} -c 'select 1' >/dev/null"),
            Engine::Mysql => "mysqladmin ping -h 127.0.0.1 -uroot -p\"$MYSQL_ROOT_PASSWORD\" --silent 2>/dev/null".into(),
            Engine::Redis => "redis-cli ping >/dev/null".into(),
        }
    }

    pub fn synchronous_script(&self, on: bool) -> Option<String> {
        (self.engine == Engine::Postgres).then(|| {
            let set = if on {
                "alter system set synchronous_standby_names = '*'"
            } else {
                "alter system reset synchronous_standby_names"
            };
            format!(
                "[ \"$({PSQL} -c 'select pg_is_in_recovery()')\" = f ] || exit 1; \
                 PGOPTIONS='-c default_transaction_read_only=off' {PSQL} -c \"{set}\" -c 'select pg_reload_conf()' >/dev/null"
            )
        })
    }

    pub fn promote_script(&self) -> String {
        match self.engine {
            Engine::Postgres => format!(
                "if [ \"$({PSQL} -c 'select pg_is_in_recovery()')\" = t ]; then {PSQL} -c 'select pg_promote(true, 60)' >/dev/null; fi; \
                 PGOPTIONS='-c default_transaction_read_only=off' {PSQL} -c 'alter system reset primary_conninfo' \
                 -c 'alter system reset primary_slot_name' -c 'alter system reset default_transaction_read_only' \
                 -c 'alter system reset synchronous_standby_names' -c 'select pg_reload_conf()' >/dev/null"
            ),
            Engine::Mysql => format!(
                "{MYSQL} -e 'STOP REPLICA; RESET REPLICA ALL; SET PERSIST super_read_only = OFF; SET PERSIST read_only = OFF;'"
            ),
            Engine::Redis => "redis-cli REPLICAOF NO ONE >/dev/null && redis-cli CLIENT UNPAUSE >/dev/null".into(),
        }
    }

    pub fn follow_script(&self, host: &str, server_id: u64) -> Seed {
        let port = self.engine.port();
        match self.engine {
            Engine::Postgres => {
                let slot = slot(server_id);
                Seed::Stopped(format!(
                    "export PGPASSWORD=\"$POSTGRES_PASSWORD\"; seed=\"$PGDATA.seed\"; \
                     rm -rf \"$seed\" && mkdir -p \"$seed\" && chown postgres:postgres \"$seed\" && chmod 700 \"$seed\" && \
                     for i in $(seq 30); do pg_isready -q -h {host} -p {port} && break; sleep 1; done; \
                     psql -h {host} -p {port} -U {ADMIN} -d {ADMIN} -AtXq -c \"select pg_create_physical_replication_slot('{slot}', true) \
                     where not exists (select from pg_replication_slots where slot_name = '{slot}')\" >/dev/null && \
                     gosu postgres pg_basebackup -h {host} -p {port} -U {ADMIN} -D \"$seed\" -R -X stream -S {slot} -c fast && \
                     rm -rf \"$PGDATA\" {ARCHIVE} && mv \"$seed\" \"$PGDATA\" || {{ rm -rf \"$seed\"; exit 1; }}"
                ))
            }
            Engine::Mysql => {
                let id = server_id % 4_000_000_000 + 2;
                Seed::Restarting {
                    first: format!(
                        "{MYSQL_ROOT}out=$(MYSQL_PWD=\"$MYSQL_ROOT_PASSWORD\" mysql -uroot -N -B -e \"STOP REPLICA; \
                         SET GLOBAL super_read_only = OFF; SET GLOBAL read_only = OFF; SET GLOBAL clone_valid_donor_list = '{host}:{port}'; \
                         CLONE INSTANCE FROM 'root'@'{host}':{port} IDENTIFIED BY '$root';\" 2>&1) && exit 0; \
                         case \"$out\" in *'ERROR 3707'*|*'Lost connection'*) exit 0;; esac; echo \"copying refused: $out\" >&2; exit 1"
                    ),
                    then: format!(
                        "[ \"$({MYSQL} -e 'select state from performance_schema.clone_status')\" = Completed ] || {{ echo \"the copy didn't complete\" >&2; exit 1; }}; \
                         {MYSQL_ROOT}{MYSQL} -e \"SET PERSIST server_id = {id}; STOP REPLICA; \
                         CHANGE REPLICATION SOURCE TO SOURCE_HOST = '{host}', SOURCE_PORT = {port}, SOURCE_USER = 'root', \
                         SOURCE_PASSWORD = '$root', SOURCE_AUTO_POSITION = 1, GET_SOURCE_PUBLIC_KEY = 1; \
                         START REPLICA; SET PERSIST read_only = ON; SET PERSIST super_read_only = ON;\""
                    ),
                }
            }
            Engine::Redis => Seed::Running(format!("redis-cli REPLICAOF {host} {port} >/dev/null")),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Answer {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Option<String>>>,
    pub truncated: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Table {
    pub name: String,
    pub rows: Option<u64>,
    pub size: Option<u64>,
    pub kind: Option<String>,
    pub expires_in: Option<i64>,
}

pub const MAX_ROWS: usize = 1000;

const READ_COMMANDS: &[&str] = &[
    "DBSIZE",
    "EXISTS",
    "GET",
    "GETRANGE",
    "HEXISTS",
    "HGET",
    "HGETALL",
    "HKEYS",
    "HLEN",
    "HMGET",
    "HVALS",
    "INFO",
    "KEYS",
    "LINDEX",
    "LLEN",
    "LRANGE",
    "MEMORY",
    "MGET",
    "PING",
    "PTTL",
    "SCAN",
    "SCARD",
    "SISMEMBER",
    "SMEMBERS",
    "SRANDMEMBER",
    "STRLEN",
    "TTL",
    "TYPE",
    "XLEN",
    "XRANGE",
    "XREVRANGE",
    "ZCARD",
    "ZCOUNT",
    "ZRANGE",
    "ZRANGEBYSCORE",
    "ZREVRANGE",
    "ZSCORE",
    "HSCAN",
    "SSCAN",
    "ZSCAN",
    "OBJECT",
];

pub fn valid_inside(name: &str) -> bool {
    (1..=63).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    for c in line.trim().chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => word.push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                started = true;
            }
            (None, c) if c.is_whitespace() => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            (None, c) => {
                word.push(c);
                started = true;
            }
        }
    }
    if started {
        words.push(word);
    }
    words
}

impl Database {
    pub fn query_script(&self, inside: &str, write: bool) -> String {
        let run = match self.engine {
            Engine::Postgres => {
                let read = if write {
                    ""
                } else {
                    " -c default_transaction_read_only=on"
                };
                format!(
                    "PGOPTIONS='-c statement_timeout=30000{read}' psql -U app -d '{inside}' -h /var/run/postgresql \
                     -X -q --csv -v ON_ERROR_STOP=1 -f -"
                )
            }
            Engine::Mysql => {
                let read = if write {
                    "SET SESSION max_execution_time = 30000"
                } else {
                    "SET SESSION transaction_read_only = 1, SESSION max_execution_time = 30000"
                };
                format!(
                    "mysql -uroot -p\"$MYSQL_ROOT_PASSWORD\" --batch --database='{inside}' --init-command='{read}'"
                )
            }
            Engine::Redis => return String::new(),
        };
        format!(
            "{run} 2>/tmp/innos-error 1>/tmp/innos-answer; code=$?; \
             if [ $code -ne 0 ]; then grep -v 'Using a password' /tmp/innos-error; else cat /tmp/innos-answer; fi; \
             rm -f /tmp/innos-error /tmp/innos-answer; exit $code"
        )
    }

    pub fn redis_allowed(&self, words: &[String], write: bool) -> bool {
        let Some(command) = words.first() else {
            return false;
        };
        let command = command.to_ascii_uppercase();
        write || READ_COMMANDS.contains(&command.as_str())
    }

    pub fn tables_script(&self, inside: &str) -> String {
        match self.engine {
            Engine::Postgres => format!(
                "psql -U app -d '{inside}' -h /var/run/postgresql -AtX -F '|' -c \"select case when n.nspname = 'public' then c.relname \
                 else n.nspname || '.' || c.relname end, case when pg_total_relation_size(c.oid) < 52428800 then (xpath('/row/c/text()', \
                 query_to_xml(format('select count(*) as c from %I.%I', n.nspname, c.relname), false, true, '')))[1]::text::bigint \
                 else greatest(c.reltuples, 0)::bigint end, pg_total_relation_size(c.oid) \
                 from pg_class c join pg_namespace n on n.oid = c.relnamespace where c.relkind in ('r', 'p') \
                 and n.nspname not in ('pg_catalog', 'information_schema') and n.nspname not like 'pg_toast%' order by 1\""
            ),
            Engine::Mysql => format!(
                "{MYSQL} -e \"select table_name, ifnull(table_rows, 0), ifnull(data_length + index_length, 0) \
                 from information_schema.tables where table_schema = '{inside}' order by 1\""
            ),
            Engine::Redis => "redis-cli --scan --pattern \"$1\" --count 1000 | head -n 200 | while IFS= read -r key; do \
                 printf '%s\\t%s\\t%s\\n' \"$key\" \"$(redis-cli type \"$key\")\" \"$(redis-cli ttl \"$key\")\"; done"
                .into(),
        }
    }

    pub fn parse_tables(&self, output: &str) -> Vec<Table> {
        let separator = if self.engine == Engine::Postgres {
            '|'
        } else {
            '\t'
        };
        output
            .lines()
            .filter(|line| !line.trim().is_empty())
            .filter_map(|line| {
                let parts: Vec<&str> = line.split(separator).collect();
                match self.engine {
                    Engine::Redis => {
                        let [name, kind, ttl] = parts.as_slice() else {
                            return None;
                        };
                        Some(Table {
                            name: (*name).to_owned(),
                            rows: None,
                            size: None,
                            kind: Some((*kind).to_owned()),
                            expires_in: ttl.parse::<i64>().ok().filter(|t| *t >= 0),
                        })
                    }
                    _ => {
                        let [name, rows, size] = parts.as_slice() else {
                            return None;
                        };
                        Some(Table {
                            name: (*name).to_owned(),
                            rows: rows.parse().ok(),
                            size: size.parse().ok(),
                            kind: None,
                            expires_in: None,
                        })
                    }
                }
            })
            .collect()
    }

    pub fn parse_answer(&self, output: &str, failed: bool) -> Answer {
        if failed {
            let error = output
                .lines()
                .map(|l| l.trim_start_matches("psql:<stdin>:").trim())
                .filter(|l| !l.is_empty() && !l.contains("Using a password"))
                .collect::<Vec<_>>()
                .join("\n");
            return Answer {
                error: Some(if error.is_empty() {
                    "It didn't run.".into()
                } else {
                    error
                }),
                ..Answer::default()
            };
        }
        let mut table: Vec<Vec<Option<String>>> = match self.engine {
            Engine::Postgres => csv(output)
                .into_iter()
                .map(|row| row.into_iter().map(Some).collect())
                .collect(),
            Engine::Mysql => output
                .lines()
                .map(|line| {
                    line.split('\t')
                        .map(|cell| (cell != "NULL").then(|| unescape_tsv(cell)))
                        .collect()
                })
                .collect(),
            Engine::Redis => output
                .lines()
                .map(|line| vec![Some(line.to_owned())])
                .collect(),
        };
        if self.engine == Engine::Redis
            && let [row] = table.as_slice()
            && let Some(Some(reply)) = row.first()
            && let Some(error) = reply.strip_prefix("(error) ")
        {
            return Answer {
                error: Some(error.to_owned()),
                ..Answer::default()
            };
        }
        if self.engine == Engine::Redis {
            let truncated = table.len() > MAX_ROWS;
            table.truncate(MAX_ROWS);
            return Answer {
                columns: vec!["reply".into()],
                rows: table,
                truncated,
                error: None,
            };
        }
        if table.is_empty() {
            return Answer::default();
        }
        let columns = table
            .remove(0)
            .into_iter()
            .map(Option::unwrap_or_default)
            .collect();
        let truncated = table.len() > MAX_ROWS;
        table.truncate(MAX_ROWS);
        Answer {
            columns,
            rows: table,
            truncated,
            error: None,
        }
    }
}

fn unescape_tsv(cell: &str) -> String {
    let mut out = String::with_capacity(cell.len());
    let mut chars = cell.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('0') => out.push('\0'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

fn csv(text: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut cell = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match (quoted, c) {
            (true, '"') if chars.peek() == Some(&'"') => {
                cell.push('"');
                chars.next();
            }
            (true, '"') => quoted = false,
            (true, c) => cell.push(c),
            (false, '"') => quoted = true,
            (false, ',') => row.push(std::mem::take(&mut cell)),
            (false, '\n') => {
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
            }
            (false, '\r') => {}
            (false, c) => cell.push(c),
        }
    }
    if !cell.is_empty() || !row.is_empty() {
        row.push(cell);
        rows.push(row);
    }
    rows
}

const REPLAY: &str = include_str!("databases/replay.sh");
const RECOVER: &str = r#"recover() {
cat > $d/recover.conf <<END
include '$PGDATA/postgresql.conf'
include '$d/restore.conf'
listen_addresses = ''
hot_standby = off
archive_mode = always
archive_command = '$archive'
$1
recovery_target_action = 'promote'
recovery_target_timeline = '$2'
END
touch "$PGDATA/recovery.signal"
chown -R postgres:postgres $d /var/lib/postgresql
gosu postgres pg_ctl -D "$PGDATA" -w -t 14400 -o "-c config_file=$d/recover.conf" start >$d/log 2>&1 || return 1
# with hot standby off, pg_ctl returns when recovery starts, not when it ends
until [ ! -e "$PGDATA/recovery.signal" ] && LC_ALL=C gosu postgres pg_controldata "$PGDATA" | grep -q 'in production'; do
gosu postgres pg_ctl -D "$PGDATA" status >/dev/null || return 1
sleep 0.5
done
gosu postgres pg_ctl -D "$PGDATA" -w -t 3600 -m fast stop >>$d/log 2>&1
}
"#;
const MYSQL_DATA: &str = "/var/lib/mysql";

impl Database {
    pub fn rewinds(&self) -> bool {
        matches!(self.engine, Engine::Postgres | Engine::Mysql)
    }

    pub fn flush_script(&self) -> String {
        match self.engine {
            Engine::Mysql => format!("{MYSQL} -e 'FLUSH BINARY LOGS'"),
            _ => format!(
                "w=$({PSQL} -c 'select pg_walfile_name(pg_switch_wal())'); i=0; \
                 until [ \"$({PSQL} -c \"select coalesce(last_archived_wal >= '$w', false) from pg_stat_archiver\")\" = t ] || [ $i -ge 30 ]; \
                 do sleep 1; i=$((i+1)); done"
            ),
        }
    }

    pub fn log_position_script(&self) -> Option<String> {
        (self.engine == Engine::Mysql)
            .then(|| format!("{MYSQL} -e 'SHOW BINARY LOG STATUS' | awk '{{print $1\":\"$2}}'"))
    }

    pub fn closed_logs_script(&self) -> String {
        match self.engine {
            Engine::Mysql => format!(
                "cur=$({MYSQL} -e 'SHOW BINARY LOG STATUS' | awk '{{print $1}}'); [ -n \"$cur\" ] || exit 0; \
                 cd {MYSQL_DATA} && for f in $(sed 's|^\\./||' binlog.index); do \
                 [ \"$f\" = \"$cur\" ] && continue; [ -f \"$f\" ] && echo \"$f $(stat -c %Y \"$f\")\"; done; true"
            ),
            _ => format!(
                "cd {ARCHIVE} 2>/dev/null || exit 0; now=$(date +%s); for f in *; do [ -s \"$f\" ] || continue; \
                 m=$(stat -c %Y \"$f\"); [ $((now - m)) -ge 10 ] && echo \"$f $m\"; done; true"
            ),
        }
    }

    pub fn read_log_script(&self, file: &str) -> String {
        match self.engine {
            Engine::Mysql => format!("cat '{MYSQL_DATA}/{file}'"),
            _ => format!("{UNPACK} '{ARCHIVE}/{file}'"),
        }
    }

    pub fn keep_archive_script(&self) -> String {
        match self.engine {
            Engine::Mysql => format!(
                "rm -rf {SCRATCH}/keep && mkdir -p {SCRATCH}/keep && cd {MYSQL_DATA} && \
                 for f in $(sed 's|^\\./||' binlog.index 2>/dev/null); do [ -f \"$f\" ] && cp \"$f\" {SCRATCH}/keep/; done; true"
            ),
            _ => format!(
                "rm -rf {SCRATCH}/keep && mkdir -p {ARCHIVE} && cp -a {ARCHIVE} {SCRATCH}/keep"
            ),
        }
    }

    pub fn identity_script(&self) -> Option<String> {
        match self.engine {
            Engine::Postgres => {
                Some(format!("{PSQL} -c 'select system_identifier from pg_control_system()'"))
            }
            Engine::Mysql => Some(format!("{MYSQL} -e \"select replace(@@server_uuid, '-', '')\"")),
            Engine::Redis => None,
        }
    }

    pub fn dated_logs_script(&self) -> Option<String> {
        (self.engine == Engine::Postgres)
            .then(|| format!("cd {ARCHIVE} 2>/dev/null || exit 0; stat -c '%n %Y' * 2>/dev/null; true"))
    }

    pub fn new_timeline_script(&self, newest: u32) -> Option<String> {
        (self.engine == Engine::Postgres).then(|| {
            format!(
                "archive='{archive}'; {RECOVER} t=$(sed -n 's/^START TIMELINE: //p' \"$PGDATA/backup_label\" 2>/dev/null); [ -n \"$t\" ] || exit 0; \
                 d=/tmp/timelines; rm -rf $d; mkdir -p $d; n=$((t+1)); \
                 while [ $n -le {newest} ]; do touch $d/$(printf %08X $n).history; n=$((n+1)); done; \
                 echo \"restore_command = 'cp $d/%f %p 2>/dev/null'\" > $d/restore.conf; \
                 rm -f \"$PGDATA/standby.signal\"; \
                 recover \"recovery_target = 'immediate'\" current || {{ tail -n 20 $d/log >&2; exit 1; }}",
                archive = archive_command(),
            )
        })
    }

    pub fn rewind_script(&self, at: u64, timeline: Option<(u32, bool)>) -> String {
        if self.engine == Engine::Mysql {
            return format!("set -- {at}\n{REPLAY}");
        }
        let target = match timeline {
            Some((_, false)) => String::new(),
            _ => format!("recovery_target_time = '{}'", timestamp(at)),
        };
        let timeline = timeline.map_or("latest".to_owned(), |(t, _)| t.to_string());
        format!(
            "archive='{archive}'; {RECOVER} d=/tmp/timelines; rm -rf $d; mkdir -p $d; \
             mkdir -p {ARCHIVE} && cp -a {SCRATCH}/keep/. {ARCHIVE}/ && rm -rf {SCRATCH}/keep || exit 1; \
             echo \"restore_command = 'test -f {ARCHIVE}/%f && {UNPACK} {ARCHIVE}/%f > %p'\" > $d/restore.conf; \
             line={timeline}; base=$(sed -n 's/^START TIMELINE: //p' \"$PGDATA/backup_label\"); \
             [ $line = latest ] || [ $line -gt \"$base\" ] || line=current; \
             recover \"{target}\" $line && exit 0; \
             if grep -q 'recovery ended before configured recovery target was reached' $d/log; then recover '' $line && exit 0; fi; \
             tail -n 20 $d/log >&2; exit 1",
            archive = archive_command(),
        )
    }

    pub fn rewound_script(&self) -> String {
        match self.engine {
            Engine::Mysql => format!("until {MYSQL} -e 'select 1' >/dev/null 2>&1; do sleep 1; done"),
            _ => format!(
                "until [ \"$({PSQL} -c 'select pg_is_in_recovery()' 2>/dev/null)\" = f ]; do sleep 1; done"
            ),
        }
    }

    pub fn oldest_archive_script(&self) -> String {
        match self.engine {
            Engine::Mysql => format!(
                "cd {MYSQL_DATA} && f=$(sed -n '1s|^\\./||p' binlog.index 2>/dev/null) && [ -n \"$f\" ] && stat -c %Y \"$f\" || true"
            ),
            _ => format!(
                "f=$(ls -tr {ARCHIVE} 2>/dev/null | head -1); [ -n \"$f\" ] && stat -c %Y \"{ARCHIVE}/$f\" || true"
            ),
        }
    }
}

fn archive_command() -> String {
    format!(
        "mkdir -p {ARCHIVE} && if [ -f {ARCHIVE}/%f ]; then {UNPACK} {ARCHIVE}/%f | cmp -s - %p; \
         else zstd -q -c %p > {ARCHIVE}/.%f.tmp && sync {ARCHIVE}/.%f.tmp && mv {ARCHIVE}/.%f.tmp {ARCHIVE}/%f && sync {ARCHIVE}; fi"
    )
}

pub fn slot(server_id: u64) -> String {
    format!("innos_{server_id}")
}

pub fn plain_time(at: u64) -> String {
    timestamp(at).trim_end_matches("+00").to_owned()
}

pub fn timestamp(at: u64) -> String {
    let days = (at / 86_400) as i64;
    let rest = at % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}+00",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

pub fn address(name: &str) -> String {
    format!("{name}.innos")
}

pub fn read_name(name: &str) -> String {
    format!("{name}{READS}")
}

fn env_name(name: &str) -> String {
    name.to_ascii_uppercase().replace('-', "_")
}

pub fn login_secret(login: &str) -> String {
    format!("USER_{}", env_name(login))
}

pub struct Use {
    pub server: String,
    pub engine: Engine,
    pub user: String,
    pub database: String,
    pub password: String,
    pub ca: Option<String>,
}

impl Use {
    fn postgres_url(&self, host: &str) -> String {
        let Self {
            user,
            database,
            password,
            ..
        } = self;
        let port = self.engine.port();
        let url = format!("postgres://{user}:{password}@{host}:{port}/{database}");
        match self.ca {
            Some(_) => format!("{url}?sslmode=verify-full&sslrootcert={}", tls::CA_PATH),
            None => url,
        }
    }
}

pub fn read_env_for(uses: &[Use], taken: impl Fn(&str) -> bool) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    let sql = uses.iter().filter(|used| used.engine != Engine::Redis);
    for (at, used) in sql.enumerate() {
        let name = read_name(&used.server);
        if used.engine != Engine::Postgres || taken(&name) {
            continue;
        }
        let url = used.postgres_url(&address(&name));
        env.insert(format!("{}_READ_URL", env_name(&used.server)), url.clone());
        if at == 0 {
            env.insert("DATABASE_READ_URL".into(), url);
        }
    }
    env
}

pub const SETTINGS: &[&str] = &[
    "archive_timeout",
    "checkpoint_timeout",
    "effective_cache_size",
    "effective_io_concurrency",
    "idle_in_transaction_session_timeout",
    "log_min_duration_statement",
    "maintenance_work_mem",
    "max_connections",
    "max_parallel_workers",
    "max_parallel_workers_per_gather",
    "max_wal_size",
    "max_worker_processes",
    "min_wal_size",
    "random_page_cost",
    "shared_buffers",
    "shared_preload_libraries",
    "statement_timeout",
    "wal_buffers",
    "wal_compression",
    "work_mem",
];

pub fn setting_problem(key: &str, value: &str) -> Option<String> {
    if !SETTINGS.contains(&key) {
        return Some(format!(
            "{key} isn't a setting innos can change. Use one of {}.",
            SETTINGS.join(", ")
        ));
    }
    let plain = (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-,".contains(&b));
    if !plain {
        return Some(format!("Set {key} to a plain value, like \"256MB\" or \"100\"."));
    }
    (key == "shared_preload_libraries"
        && !value
            .split(',')
            .all(|library| ["pg_stat_statements", "auto_explain"].contains(&library)))
    .then(|| "shared_preload_libraries can hold pg_stat_statements and auto_explain.".into())
}

pub fn env_for(uses: &[Use]) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    let mut first_sql = true;
    let mut first_redis = true;
    for used in uses {
        let Use {
            server: name,
            engine,
            user,
            database,
            password,
            ca,
        } = used;
        let host = address(name);
        let port = engine.port();
        let verify = ca.is_some() && *engine == Engine::Postgres;
        if let Some(ca) = ca.as_ref().filter(|_| verify) {
            env.insert(tls::CA_ENV.into(), ca.clone());
        }
        let url = match engine {
            Engine::Postgres => used.postgres_url(&host),
            Engine::Mysql => format!("mysql://{user}:{password}@{host}:{port}/{database}"),
            Engine::Redis => format!("redis://:{password}@{host}:{port}"),
        };
        env.insert(format!("{}_URL", env_name(name)), url.clone());
        match engine {
            Engine::Postgres | Engine::Mysql if first_sql => {
                first_sql = false;
                env.insert("DATABASE_URL".into(), url);
                let prefix = if *engine == Engine::Postgres {
                    "PG"
                } else {
                    "MYSQL_"
                };
                let keys = ["HOST", "PORT", "USER", "PASSWORD", "DATABASE"];
                let values = [
                    host.clone(),
                    port.to_string(),
                    user.clone(),
                    password.clone(),
                    database.clone(),
                ];
                for (key, value) in keys.iter().zip(values) {
                    env.insert(format!("{prefix}{key}"), value);
                }
                if verify {
                    env.insert("PGSSLMODE".into(), "verify-full".into());
                    env.insert("PGSSLROOTCERT".into(), tls::CA_PATH.into());
                }
            }
            Engine::Redis if first_redis => {
                first_redis = false;
                env.insert("REDIS_URL".into(), url);
                env.insert("REDIS_HOST".into(), host.clone());
                env.insert("REDIS_PORT".into(), port.to_string());
                env.insert("REDIS_PASSWORD".into(), password.clone());
            }
            _ => {}
        }
    }
    env
}

pub fn password() -> String {
    const LETTERS: &[u8] = b"abcdefghijkmnopqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut bytes = [0u8; 32];
    aws_lc_rs::rand::fill(&mut bytes).expect("random bytes");
    bytes
        .iter()
        .map(|b| LETTERS[usize::from(*b) % LETTERS.len()] as char)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prunes_only_old_logs_that_reached_the_bucket() {
        let postgres = Database {
            engine: Engine::Postgres,
            version: "17".into(),
        };
        let day = 24 * 60 * 60;
        let now = 100 * day;
        let listing = format!(
            "000000010000000000000001 {}\n000000010000000000000002 {}\n000000010000000000000003 {}\n",
            now - 10 * day,
            now - 10 * day,
            now - day
        );
        assert_eq!(
            postgres.prune_archive_script(7, &listing, now, None).as_deref(),
            Some(
                "cd /var/lib/postgresql/archive && rm -f -- 000000010000000000000001 000000010000000000000002"
            )
        );
        let sent = |file: &str| file.ends_with('1');
        assert_eq!(
            postgres
                .prune_archive_script(7, &listing, now, Some(&sent))
                .as_deref(),
            Some("cd /var/lib/postgresql/archive && rm -f -- 000000010000000000000001")
        );
        assert!(
            postgres
                .prune_archive_script(7, &listing, now, Some(&|_: &str| false))
                .is_none()
        );
    }

    #[test]
    fn limits_memory_and_processors_only_when_asked() {
        for engine in [Engine::Postgres, Engine::Mysql, Engine::Redis] {
            let db = Database {
                engine,
                version: engine.default_version().into(),
            };
            assert!(!db.compose().contains("mem_limit") && !db.compose().contains("cpus"));
            let limits = Limits {
                memory: Some(1280 << 20),
                cpus: Some(1.5),
            };
            let compose = db.compose_with(&BTreeMap::new(), false, &limits);
            assert!(compose.contains("\n    mem_limit: 1342177280\n    cpus: 1.5\n    expose:"));
        }
    }

    #[test]
    fn tunes_postgres_only_with_known_plain_settings() {
        let pg = Database {
            engine: Engine::Postgres,
            version: "18".into(),
        };
        let settings = BTreeMap::from([
            ("shared_buffers".to_owned(), "1GB".to_owned()),
            ("work_mem".to_owned(), "16MB".to_owned()),
        ]);
        let compose = pg.compose_with(&settings, false, &Limits::default());
        assert!(compose.contains(r#""archive_timeout=60", "-c", "shared_buffers=1GB", "-c", "work_mem=16MB"]"#));
        assert_eq!(pg.compose_with(&BTreeMap::new(), false, &Limits::default()), pg.compose());
        assert!(setting_problem("shared_buffers", "1GB").is_none());
        assert!(setting_problem("archive_command", "x").is_some());
        assert!(setting_problem("work_mem", "1\" -c x=\"y").is_some());
        assert!(setting_problem("shared_preload_libraries", "pg_stat_statements").is_none());
        assert!(setting_problem("shared_preload_libraries", "evil").is_some());
    }

    #[test]
    fn refuses_changes_that_would_start_an_empty_database() {
        let postgres = |version: &str| {
            Database {
                engine: Engine::Postgres,
                version: version.into(),
            }
            .compose()
        };
        let redis = |version: &str| {
            Database {
                engine: Engine::Redis,
                version: version.into(),
            }
            .compose()
        };
        assert_eq!(
            Database::labelled(&postgres("17")),
            Some((Engine::Postgres, "17".into()))
        );
        let saved = r#"{
  "services": { "db": { "labels": {
    "innos.database": "postgres:17",
    "innos.mesh": "main"
  } } }
}"#;
        assert_eq!(
            Database::labelled(saved),
            Some((Engine::Postgres, "17".into()))
        );
        assert!(Database::change_refused(saved, &postgres("17")).is_none());
        assert!(Database::change_refused(saved, &postgres("18")).is_some());
        assert!(Database::change_refused(&postgres("17"), &postgres("17")).is_none());
        assert!(Database::change_refused(&postgres("17"), &postgres("18")).is_some());
        assert!(Database::change_refused(&postgres("17"), &redis("8")).is_some());
        assert!(Database::change_refused(&postgres("17"), "services: {}\n").is_some());
        assert!(Database::change_refused("services: {}\n", &postgres("18")).is_none());
    }

    #[test]
    fn the_admin_password_follows_its_secret() {
        let saved = |engine: &str, env: serde_json::Value| {
            serde_json::json!({ "services": { SERVICE: { "labels": { LABEL: engine }, "environment": env } } }).to_string()
        };
        let pg = |p: &str| Admin::of(&saved("postgres:18", serde_json::json!({ "POSTGRES_PASSWORD": p }))).unwrap();
        assert_eq!(pg("a$$b"), pg("a$$b"));
        assert!(pg("old").change(&pg("a$$'b")).1.contains("PASSWORD 'a$''b'"));
        assert!(pg("old").forget_old().is_none());

        let my = |p: &str, root: &str| {
            Admin::of(&saved(
                "mysql:8.4",
                serde_json::json!({ "MYSQL_PASSWORD": p, "MYSQL_ROOT_PASSWORD": root }),
            ))
            .unwrap()
        };
        let (_, input) = my("same", "old").change(&my("same", "n\\'ew"));
        assert!(input.starts_with("old\nn\\'ew\nALTER USER 'root'@'%' IDENTIFIED BY 'n\\\\''ew' RETAIN"));
        assert!(!input.contains("'app'"));
        assert!(Admin::of(&saved("redis:8", serde_json::json!({}))).is_none());
        assert!(Admin::of("services: {}\n").is_none());
    }

    #[test]
    fn mysql_replays_its_log_without_tools_its_image_lacks() {
        let mysql = Database { engine: Engine::Mysql, version: "8.4".into() };
        let script = mysql.rewind_script(7, None);
        assert!(script.starts_with("set -- 7\n"));
        assert!(!script.contains("mysqlbinlog"));
    }

    #[test]
    fn a_new_copy_is_untouched_until_it_holds_something() {
        let holding = |name: &str, size| Stats {
            inside: vec![Inside { name: name.into(), size, owner: None }],
            ..Stats::default()
        };
        assert!(holding("app", 7 << 20).untouched());
        assert!(!holding("app", 70 << 20).untouched());
        assert!(!holding("shop", 0).untouched());
        assert!(!Stats { keys: Some(1), ..Stats::default() }.untouched());
    }

    #[test]
    fn every_engine_has_its_default_version() {
        for engine in [Engine::Postgres, Engine::Mysql, Engine::Redis] {
            assert!(engine.versions().contains(&engine.default_version()));
        }
    }

    #[test]
    fn the_label_names_the_engine_and_version() {
        let db = Database {
            engine: Engine::Postgres,
            version: "18".into(),
        };
        assert!(db.compose().contains("innos.database: \"postgres:18\""));
        assert_eq!(Database::from_label("postgres:18"), Some(db));
        assert_eq!(Database::from_label("postgres:12"), None);
    }

    #[test]
    fn reads_each_engines_numbers() {
        let pg = Database {
            engine: Engine::Postgres,
            version: "18".into(),
        };
        let stats = pg
            .parse_stats("7700000|3|100|5120|990|10\napp|7600000|app\npostgres|7500000|app\nt|streaming|0.25|0|83886080|f|t|innos_3\n")
            .unwrap();
        assert!(stats.standby && stats.following);
        assert_eq!(stats.lag, Some(0.25));
        assert_eq!(stats.position, Some(83_886_080));
        assert!(!stats.fenced && stats.archive_failing);
        assert_eq!(stats.slot.as_deref(), Some("innos_3"));
        let fenced = pg
            .parse_stats("1|1|100|1|1|1\nf||0|1|99|t|f|\n")
            .unwrap();
        assert!(!fenced.standby && fenced.fenced && !fenced.synchronous);
        let waiting = pg
            .parse_stats("1|1|100|1|1|1\nf||0|1|99|f|f||t\n")
            .unwrap();
        assert!(waiting.synchronous && !waiting.fenced);
        assert_eq!(stats.inside.len(), 2);
        assert_eq!(
            (stats.size, stats.connections, stats.max_connections),
            (7_700_000, 3, Some(100))
        );
        assert_eq!(stats.inside[0].name, "app");
        assert_eq!(stats.inside[0].owner.as_deref(), Some("app"));

        let mysql = Database {
            engine: Engine::Mysql,
            version: "8.4".into(),
        };
        let stats = mysql
            .parse_stats("2048\n4\n151\n900\n1000\n10\napp\t2048\nrole|0||1\n")
            .unwrap();
        assert!(!stats.standby);
        assert_eq!(stats.standbys, 1);
        assert_eq!((stats.hits, stats.misses), (990, 10));
        assert_eq!(stats.inside[0].size, 2048);
        let fenced = mysql
            .parse_stats("2048\n4\n151\n900\n1000\n10\nrole|1||0\n")
            .unwrap();
        assert!(fenced.standby && fenced.fenced);
        let replica = mysql
            .parse_stats("2048\n4\n151\n900\n1000\n10\nrole|1|ON|0\n")
            .unwrap();
        assert!(replica.standby && !replica.fenced);

        let redis = Database {
            engine: Engine::Redis,
            version: "8".into(),
        };
        let stats = redis
            .parse_stats("# Memory\r\nused_memory:1024\r\nmaxmemory:0\r\nconnected_clients:2\r\nrole:slave\r\nmaster_link_status:up\r\nslave_repl_offset:42\r\nmaster_last_io_seconds_ago:1\r\ndb0:keys=5,expires=1,avg_ttl=0\r\ndb1:keys=2,expires=0\r\n")
            .unwrap();
        assert_eq!(
            (stats.keys, stats.max_memory, stats.memory),
            (Some(7), None, Some(1024))
        );
        assert!(stats.standby && stats.following);
        assert_eq!(stats.lag, None);
        assert_eq!(stats.position, Some(42));
    }

    #[test]
    fn postgres_archives_and_seeds_without_losing_what_it_has() {
        let pg = Database {
            engine: Engine::Postgres,
            version: "18".into(),
        };
        let compose = pg.compose();
        assert!(compose.contains("POSTGRES_USER: app"));
        assert!(compose.contains("mv /var/lib/postgresql/archive/.%f.tmp /var/lib/postgresql/archive/%f"));
        assert!(compose.contains("zstd -q -c %p > /var/lib/postgresql/archive/.%f.tmp && sync"));
        assert!(compose.contains("zstd -dqcf /var/lib/postgresql/archive/%f | cmp -s - %p"));
        assert!(pg.rewind_script(0, None).contains("zstd -dqcf /var/lib/postgresql/archive/%f > %p"));
        assert!(pg.rewind_script(0, Some((3, true))).contains("recovery_target_time ="));
        assert!(!pg.rewind_script(0, Some((3, false))).contains("recovery_target_time ="));
        assert_eq!(pg.read_log_script("a"), "zstd -dqcf '/var/lib/postgresql/archive/a'");
        let crate::databases::Seed::Stopped(seed) = pg.follow_script("main.innos", 7) else {
            panic!("postgres seeds while stopped");
        };
        let copied = seed.find("pg_basebackup").unwrap();
        let replaced = seed.find("rm -rf \"$PGDATA\"").unwrap();
        assert!(copied < replaced, "the old copy is only removed after the new one is complete");
        assert!(seed.contains("-S innos_7"));
        let prepare = pg.prepare_script(&[7, 9]).unwrap();
        assert!(prepare.contains("'innos_7'") && prepare.contains("'innos_9'"));
        assert!(prepare.contains("pg_drop_replication_slot"));
        assert!(!pg.prepare_script(&[]).unwrap().contains("pg_drop_replication_slot"));
        assert!(pg.dump_script().contains("pg_verifybackup"));
    }

    #[test]
    fn reads_answers_from_each_engine() {
        let pg = Database {
            engine: Engine::Postgres,
            version: "18".into(),
        };
        let answer = pg.parse_answer("id,name\n1,\"Ada, Byron\"\n2,\"say \"\"hi\"\"\"\n", false);
        assert_eq!(answer.columns, vec!["id", "name"]);
        assert_eq!(answer.rows[0][1].as_deref(), Some("Ada, Byron"));
        assert_eq!(answer.rows[1][1].as_deref(), Some("say \"hi\""));
        let failed = pg.parse_answer(
            "psql:<stdin>:1: ERROR:  relation \"nope\" does not exist\n",
            true,
        );
        assert_eq!(
            failed.error.as_deref(),
            Some("1: ERROR:  relation \"nope\" does not exist")
        );

        let mysql = Database {
            engine: Engine::Mysql,
            version: "8.4".into(),
        };
        let answer = mysql.parse_answer("id\tnote\n1\tNULL\n2\ta\\tb\n", false);
        assert_eq!(answer.rows[0][1], None);
        assert_eq!(answer.rows[1][1].as_deref(), Some("a\tb"));
        assert!(!mysql.redis_allowed(&[], false));
    }

    #[test]
    fn splits_commands_into_words_and_keeps_redis_read_only() {
        assert_eq!(
            words(r#"SET "my key" 'a b' c"#),
            vec!["SET", "my key", "a b", "c"]
        );
        assert_eq!(words(r#"GET """#), vec!["GET", ""]);
        let redis = Database {
            engine: Engine::Redis,
            version: "8".into(),
        };
        assert!(redis.redis_allowed(&words("get session:1"), false));
        assert!(!redis.redis_allowed(&words("flushall"), false));
        assert!(redis.redis_allowed(&words("flushall"), true));
        let failed = redis.parse_answer(
            "(error) READONLY You can't write against a read only replica.\n",
            false,
        );
        assert_eq!(
            failed.error.as_deref(),
            Some("READONLY You can't write against a read only replica.")
        );
        let tables = redis.parse_tables("session:1\thash\t3600\nconfig\tstring\t-1\n");
        assert_eq!(tables[0].expires_in, Some(3600));
        assert_eq!(tables[1].expires_in, None);
    }

    #[test]
    fn writes_moments_as_postgres_timestamps() {
        assert_eq!(timestamp(0), "1970-01-01 00:00:00+00");
        assert_eq!(timestamp(1_796_563_930), "2026-12-06 13:32:10+00");
        assert_eq!(timestamp(951_782_400), "2000-02-29 00:00:00+00");
    }

    #[test]
    fn services_get_urls_for_each_database_and_plain_names_for_the_first() {
        let using = |server: &str, engine, database: &str, password: &str| Use {
            server: server.into(),
            engine,
            user: "api".into(),
            database: database.into(),
            password: password.into(),
            ca: None,
        };
        let env = env_for(&[
            using("main", Engine::Postgres, "shop", "pw"),
            using("old-db", Engine::Mysql, "api", "pw2"),
            using("cache", Engine::Redis, "api", "pw3"),
        ]);
        assert_eq!(
            env["DATABASE_URL"],
            "postgres://api:pw@main.innos:5432/shop"
        );
        assert_eq!(env["OLD_DB_URL"], "mysql://api:pw2@old-db.innos:3306/api");
        assert_eq!(env["PGHOST"], "main.innos");
        assert_eq!(env["PGUSER"], "api");
        assert_eq!(env["PGDATABASE"], "shop");
        assert!(!env.contains_key("MYSQL_HOST"));
        assert_eq!(env["REDIS_URL"], "redis://:pw3@cache.innos:6379");
        assert!(!env.contains_key("PGSSLMODE") && !env.contains_key(tls::CA_ENV));

        let secure = || Use {
            ca: Some("PEM".into()),
            ..using("main", Engine::Postgres, "shop", "pw")
        };
        let free = |_: &str| false;
        let read = "postgres://api:pw@main-read.innos:5432/shop?sslmode=verify-full&sslrootcert=/etc/innos/ca.crt";
        assert_eq!(
            read_env_for(&[using("cache", Engine::Redis, "api", "pw"), secure()], free),
            BTreeMap::from([
                ("DATABASE_READ_URL".to_owned(), read.to_owned()),
                ("MAIN_READ_URL".to_owned(), read.to_owned()),
            ])
        );
        let second = read_env_for(&[using("old", Engine::Mysql, "api", "pw"), secure()], free);
        assert_eq!(second.keys().collect::<Vec<_>>(), ["MAIN_READ_URL"]);
        assert!(read_env_for(&[secure()], |name| name == "main-read").is_empty());

        let verified = env_for(&[secure()]);
        assert_eq!(
            verified["DATABASE_URL"],
            "postgres://api:pw@main.innos:5432/shop?sslmode=verify-full&sslrootcert=/etc/innos/ca.crt"
        );
        assert_eq!(verified["PGSSLMODE"], "verify-full");
        assert_eq!(verified["PGSSLROOTCERT"], tls::CA_PATH);
        assert_eq!(verified[tls::CA_ENV], "PEM");
    }

    #[test]
    fn postgres_starts_with_its_certificate_when_asked() {
        let pg = Database {
            engine: Engine::Postgres,
            version: "18".into(),
        };
        let plain = pg.compose();
        assert!(!plain.contains("ssl=on") && !plain.contains("entrypoint"));
        let secure = pg.compose_with(&BTreeMap::new(), true, &Limits::default());
        assert!(secure.contains(r#""-c", "ssl=on", "-c", "ssl_cert_file=/run/innos-tls/server.crt""#));
        assert!(secure.contains("TLS_CERT: ${TLS_CERT}"));
        assert!(secure.contains(r#"exec docker-entrypoint.sh "$$@"', 'innos-tls']"#));
        assert!(secure.contains(r#""ssl_groups=X25519MLKEM768:X25519:prime256v1"]"#));
        let old = Database {
            engine: Engine::Postgres,
            version: "17".into(),
        };
        let old = old.compose_with(&BTreeMap::new(), true, &Limits::default());
        assert!(old.contains("ssl=on") && !old.contains("ssl_groups"));
        let redis = Database {
            engine: Engine::Redis,
            version: "8".into(),
        };
        assert_eq!(redis.compose_with(&BTreeMap::new(), true, &Limits::default()), redis.compose());
    }
}
