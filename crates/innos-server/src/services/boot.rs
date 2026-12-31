//! After a restart, Docker starts containers before innos knows whether they still belong here, so `hold` runs before
//! Docker and keeps them stopped. innos starts each one once the cluster has confirmed its place.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{process::Command, time::sleep};

use super::{COMPOSE_FILE, PREFIX, PROJECT_LABEL, Services, valid_name};
use crate::{cluster::DeployState, node::Node};
use innos::error::Result;

const FILE: &str = "held.json";
const DROP_IN: &str = "/etc/systemd/system/docker.service.d/innos.conf";
const EVERY: Duration = Duration::from_secs(1);
const IDLE: Duration = Duration::from_secs(5);
const ALONE_AFTER: Duration = Duration::from_secs(60);
const READ_ONLY: &str = r#"[ -f "$PGDATA/PG_VERSION" ] && [ ! -f "$PGDATA/standby.signal" ] || exit 0
printf "\ndefault_transaction_read_only = 'on'\n" >> "$PGDATA/postgresql.auto.conf" && sync"#;

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
struct Held {
    boot: String,
    docker: PathBuf,
    #[serde(default)]
    containers: BTreeMap<String, Kept>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct Kept {
    service: String,
    restart: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Verdict {
    Start,
    ReadOnly,
    Leave,
    Wait,
}

fn load(data_dir: &Path) -> io::Result<Option<Held>> {
    match fs::read_to_string(data_dir.join(FILE)) {
        Ok(text) => Ok(Some(serde_json::from_str(&text)?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn save(data_dir: &Path, held: &Held) -> io::Result<()> {
    innos::write_private(&data_dir.join(FILE), &serde_json::to_string(held)?)
}

fn this_boot() -> io::Result<String> {
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    // In a container the boot is the host's, so when the first process started counts too.
    let first = fs::read_to_string("/proc/1/stat")?;
    let started = first.rsplit(')').next().and_then(|rest| rest.split_whitespace().nth(19)).unwrap_or_default();
    Ok(format!("{}:{started}", boot.trim()))
}

fn read(path: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

/// What Docker would start by itself, if it's one of the services in `services`.
fn starts_itself(config: &Value, host: &Value, services: &Path) -> Option<Kept> {
    let service = config["Config"]["Labels"][PROJECT_LABEL].as_str()?.strip_prefix(PREFIX)?;
    let restart = host["RestartPolicy"]["Name"].as_str()?;
    let starts = match restart {
        "always" => true,
        "unless-stopped" => config["HasBeenManuallyStopped"] != true,
        _ => false,
    };
    let ran = config["HasBeenStartedBefore"] != false;
    (starts && ran && valid_name(service) && services.join(service).join(COMPOSE_FILE).exists())
        .then(|| Kept { service: service.to_owned(), restart: restart.to_owned() })
}

/// Has to run while Docker is stopped, because Docker only reads these files when it starts.
pub fn hold(data_dir: &Path) -> io::Result<()> {
    hold_since(data_dir, this_boot()?)
}

fn hold_since(data_dir: &Path, boot: String) -> io::Result<()> {
    let Some(mut held) = load(data_dir)?.filter(|held| held.boot != boot) else {
        return Ok(());
    };
    held.boot = boot;
    let mut changes = Vec::new();
    for entry in fs::read_dir(held.docker.join("containers"))? {
        let entry = entry?;
        let path = entry.path().join("hostconfig.json");
        let (Ok(config), Ok(mut host)) = (read(&entry.path().join("config.v2.json")), read(&path)) else {
            continue;
        };
        if let Some(kept) = starts_itself(&config, &host, &data_dir.join("services")) {
            host["RestartPolicy"] = json!({ "Name": "no", "MaximumRetryCount": 0 });
            held.containers.insert(entry.file_name().to_string_lossy().into_owned(), kept);
            changes.push((path, host.to_string()));
        }
    }
    save(data_dir, &held)?;
    for (path, host) in changes {
        innos::write_private(&path, &host)?;
    }
    Ok(())
}

fn verdict(service: &str, database: bool, me: Option<u64>, state: &DeployState, fresh: bool, alone: bool) -> Verdict {
    if !fresh && !alone {
        return Verdict::Wait;
    }
    let placed = state.placed.get(service);
    let here = match placed {
        Some(on) => me.is_some_and(|me| on.contains(&me)),
        None => !state.retired.contains(service),
    };
    let writes = match state.writers.get(service) {
        Some(writer) => Some(writer.server) == me,
        None => fresh,
    };
    let only = placed.is_some_and(|on| on.len() == 1);
    match (here, database) {
        (false, _) => Verdict::Leave,
        (true, true) if !writes || !(fresh || only) => Verdict::ReadOnly,
        (true, _) => Verdict::Start,
    }
}

impl Services {
    fn data_dir(&self) -> &Path {
        self.dir.parent().unwrap_or(&self.dir)
    }

    pub(super) fn held_in(dir: &Path) -> BTreeSet<String> {
        let held = load(dir.parent().unwrap_or(dir)).ok().flatten().unwrap_or_default();
        held.containers.into_values().map(|kept| kept.service).collect()
    }

    pub(super) fn is_held(&self, name: &str) -> bool {
        self.held.lock().unwrap().contains(name)
    }

    /// Makes a stopped database start read-only. The leader lifts that if this copy takes the writes.
    pub(super) async fn start_read_only(&self, name: &str) -> Result<()> {
        // MySQL and Redis can only be told once they run, which the fence does within a second.
        let postgres = |d: crate::databases::Database| d.engine == crate::databases::Engine::Postgres;
        if !self.database(name).await.is_some_and(postgres) {
            return Ok(());
        }
        let part = crate::databases::SERVICE;
        self.compose_copy(name, &["run", "--rm", "--no-deps", "-T", "--entrypoint", "sh", part, "-c", READ_ONLY])
            .await
            .map(drop)
    }

    /// Whether it could start them. While a deploy or a backup works on the service, that starts them instead.
    async fn start_held(&self, name: &str, held: &[(String, String)], read_only: bool) -> Result<bool> {
        let lock = self.locks.lock().unwrap().entry(name.to_owned()).or_default().clone();
        let Ok(_guard) = lock.try_lock_owned() else {
            return Ok(false);
        };
        let found = self.docker.containers().await?;
        let stopped = |id: &str| found.iter().any(|c| c.id == id && matches!(c.state.as_str(), "exited" | "created" | "dead"));
        let ids: Vec<&str> = held.iter().map(|(id, _)| id.as_str()).filter(|id| stopped(id)).collect();
        if !ids.is_empty() {
            if read_only {
                self.start_read_only(name).await?;
            }
            self.docker(&[&["start"], &ids[..]].concat()).await?;
        }
        Ok(true)
    }

    async fn restore_restart(&self, held: &[(String, String)]) -> Result<()> {
        for (id, restart) in held {
            self.docker(&["update", "--restart", restart, id]).await?;
        }
        Ok(())
    }
}

async fn set_drop_in(wanted: Option<&str>) -> io::Result<()> {
    let ours = fs::read_to_string("/proc/self/cgroup").is_ok_and(|groups| groups.contains("innos.slice"));
    if !ours || fs::read_to_string(DROP_IN).ok().as_deref() == wanted {
        return Ok(());
    }
    match wanted {
        Some(text) => {
            fs::create_dir_all(Path::new(DROP_IN).with_file_name(""))?;
            fs::write(DROP_IN, text)?;
        }
        None => fs::remove_file(DROP_IN)?,
    }
    let done = Command::new("systemctl").arg("daemon-reload").output().await?;
    match done.status.success() {
        true => Ok(()),
        false => Err(io::Error::other(String::from_utf8_lossy(&done.stderr).trim().to_owned())),
    }
}

/// Gets the next restart ready, or puts everything back when this server isn't in a cluster.
async fn prepare(server: &Node, root: &mut Option<PathBuf>) -> Result<()> {
    let data_dir = server.services.data_dir();
    let had = load(data_dir)?;
    if !server.cluster.in_cluster() {
        if had.is_some_and(|held| held.containers.is_empty()) {
            set_drop_in(None).await?;
            fs::remove_file(data_dir.join(FILE))?;
        }
        return Ok(());
    }
    let docker = match root {
        Some(root) => root,
        None => {
            let said = server.services.docker(&["info", "--format", "{{.DockerRootDir}}"]).await?;
            root.insert(PathBuf::from(String::from_utf8_lossy(&said).trim()))
        }
    };
    let ready = Held {
        boot: this_boot()?,
        docker: docker.clone(),
        containers: had.clone().unwrap_or_default().containers,
    };
    if had.as_ref() != Some(&ready) {
        save(data_dir, &ready)?;
    }
    let text = format!(
        "[Service]\nExecStartPre=-/usr/bin/timeout 20 \"{}\" hold \"{}\"\n",
        std::env::current_exe()?.display(),
        data_dir.display()
    );
    Ok(set_drop_in(Some(&text)).await?)
}

async fn pass(server: &Node, alone: bool) -> Result<()> {
    let services = &server.services;
    let data_dir = services.data_dir();
    let Some(mut held) = load(data_dir)?.filter(|held| !held.containers.is_empty()) else {
        services.held.lock().unwrap().clear();
        return Ok(());
    };
    let before = held.clone();
    let found = services.docker.containers().await?;
    held.containers.retain(|id, _| found.iter().any(|c| c.id == *id));

    let clustered = server.cluster.in_cluster();
    let fresh = clustered && server.cluster.confirm_fresh().await;
    let state = server.cluster.deploy_state().await.unwrap_or_default();
    let me = server.cluster.me().await;

    let mut groups: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for (id, kept) in &held.containers {
        groups.entry(kept.service.clone()).or_default().push((id.clone(), kept.restart.clone()));
    }
    let started = join_all(groups.iter().map(|(name, ids)| {
        let (state, found) = (&state, &found);
        async move {
            let running = ids.iter().all(|(id, _)| found.iter().any(|c| c.id == *id && c.state == "running"));
            let free = running || !clustered || !services.is_deployed(name).await.unwrap_or(true);
            let verdict = match free {
                true => Verdict::Start,
                false => verdict(name, services.database(name).await.is_some(), me, state, fresh, alone),
            };
            if matches!(verdict, Verdict::Wait | Verdict::Leave) {
                return None;
            }
            let read_only = verdict == Verdict::ReadOnly;
            let result = async {
                if !running {
                    if !services.start_held(name, ids, read_only).await? {
                        return Ok(false);
                    }
                    tracing::info!(service = name, read_only, "started after the restart");
                }
                services.restore_restart(ids).await?;
                Ok::<_, innos::error::AppError>(true)
            };
            match result.await {
                Ok(done) => done.then(|| name.clone()),
                Err(error) => {
                    tracing::warn!(%error, service = name, "starting after the restart");
                    None
                }
            }
        }
    }))
    .await;
    let started: BTreeSet<String> = started.into_iter().flatten().collect();
    held.containers.retain(|_, kept| !started.contains(&kept.service));
    *services.held.lock().unwrap() = held.containers.values().map(|kept| kept.service.clone()).collect();
    if held != before {
        save(data_dir, &held)?;
    }
    Ok(())
}

pub async fn keep_released(server: Node) {
    let since = Instant::now();
    let mut root = None;
    let mut said = String::new();
    loop {
        let alone = since.elapsed() >= ALONE_AFTER;
        let result = match pass(&server, alone).await {
            Ok(()) => prepare(&server, &mut root).await,
            failed => failed,
        };
        let problem = result.err().map(|error| error.to_string()).unwrap_or_default();
        if !problem.is_empty() && problem != said {
            tracing::warn!(error = problem, "getting services ready for a restart");
        }
        said = problem;
        let waiting = !alone && !server.services.held.lock().unwrap().is_empty();
        sleep(if waiting { EVERY } else { IDLE }).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cluster::Writer;

    fn state(placed: &[u64], writer: Option<u64>) -> DeployState {
        let mut state = DeployState::default();
        state.placed.insert("main".into(), placed.iter().copied().collect());
        if let Some(server) = writer {
            let writer: Writer = serde_json::from_value(json!({ "server": server, "since": 0 })).unwrap();
            state.writers.insert("main".into(), writer);
        }
        state
    }

    #[test]
    fn nothing_starts_before_the_cluster_confirms_it() {
        let here = state(&[1, 2], Some(1));
        for database in [true, false] {
            assert_eq!(verdict("main", database, Some(1), &here, false, false), Verdict::Wait);
            assert_eq!(verdict("main", database, Some(1), &here, true, false), Verdict::Start);
        }
    }

    #[test]
    fn a_service_that_moved_away_stays_stopped() {
        let moved = state(&[2, 3], None);
        assert_eq!(verdict("main", false, Some(1), &moved, true, false), Verdict::Leave);
        assert_eq!(verdict("main", false, Some(1), &moved, false, true), Verdict::Leave);
        let mut unknown = DeployState::default();
        assert_eq!(verdict("main", false, Some(1), &unknown, true, false), Verdict::Start);
        unknown.retired.insert("main".into());
        assert_eq!(verdict("main", false, Some(1), &unknown, true, false), Verdict::Leave);
    }

    #[test]
    fn a_database_only_takes_writes_when_it_surely_still_has_them() {
        let taken = state(&[1, 2], Some(2));
        assert_eq!(verdict("main", true, Some(1), &taken, true, false), Verdict::ReadOnly);
        let mine = state(&[1, 2], Some(1));
        assert_eq!(verdict("main", true, Some(1), &mine, false, true), Verdict::ReadOnly);
        assert_eq!(verdict("main", false, Some(1), &mine, false, true), Verdict::Start);
        let only = state(&[1], Some(1));
        assert_eq!(verdict("main", true, Some(1), &only, false, true), Verdict::Start);
        assert_eq!(verdict("main", true, None, &DeployState::default(), false, true), Verdict::ReadOnly);
    }

    #[test]
    fn holds_only_services_docker_would_start_and_once_per_boot() {
        let dir = std::env::temp_dir().join(format!("innos-boot-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let containers = dir.join("docker/containers");
        let big = 9_007_199_254_740_993_u64;
        let add = |id: &str, project: &str, restart: &str, stopped: bool| {
            let at = containers.join(id);
            fs::create_dir_all(&at).unwrap();
            let config = json!({
                "HasBeenManuallyStopped": stopped,
                "HasBeenStartedBefore": true,
                "Config": { "Labels": { PROJECT_LABEL: project } },
            });
            fs::write(at.join("config.v2.json"), config.to_string()).unwrap();
            let host = json!({ "Memory": big, "RestartPolicy": { "Name": restart, "MaximumRetryCount": 0 } });
            fs::write(at.join("hostconfig.json"), host.to_string()).unwrap();
        };
        let host = |id: &str| read(&containers.join(id).join("hostconfig.json")).unwrap();
        let policy = |id: &str| host(id)["RestartPolicy"]["Name"].clone();
        fs::create_dir_all(dir.join("services/web")).unwrap();
        fs::write(dir.join("services/web").join(COMPOSE_FILE), "services: {}").unwrap();
        add("web", "innos-web", "unless-stopped", false);
        add("stopped", "innos-web", "unless-stopped", true);
        add("once", "innos-web", "no", false);
        add("other", "blog", "unless-stopped", false);
        add("unknown", "innos-sync", "unless-stopped", false);

        hold_since(&dir, "second".into()).unwrap();
        assert_eq!(policy("web"), "unless-stopped", "it isn't in a cluster");

        save(&dir, &Held { boot: "first".into(), docker: dir.join("docker"), ..Held::default() }).unwrap();
        hold_since(&dir, "first".into()).unwrap();
        assert_eq!(policy("web"), "unless-stopped", "only Docker restarted");

        hold_since(&dir, "second".into()).unwrap();
        assert_eq!(policy("web"), "no");
        assert_eq!(host("web")["Memory"], big);
        for id in ["stopped", "other", "unknown"] {
            assert_eq!(policy(id), "unless-stopped", "{id}");
        }
        let kept = Kept { service: "web".into(), restart: "unless-stopped".into() };
        assert_eq!(load(&dir).unwrap().unwrap().containers, BTreeMap::from([("web".to_owned(), kept.clone())]));

        hold_since(&dir, "third".into()).unwrap();
        assert_eq!(load(&dir).unwrap().unwrap().containers["web"], kept, "it restarted again before innos started it");
        fs::remove_dir_all(&dir).unwrap();
    }
}
