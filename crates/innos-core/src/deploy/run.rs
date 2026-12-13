use std::{
    collections::{BTreeMap, BTreeSet},
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use serde::Serialize;
use serde_json::{Value, json};
use tokio::time::{interval, sleep};

use super::{
    Kind, Source, Spec,
    git::Git,
    parse_toml,
    plan::{Held, Installed, Plan, Server as Member, Step, World, plan},
};
use crate::{
    api::{Server, relayed, relayed_json},
    cluster::{About, DeployChange, DeployState, Health, Origin, ReleaseStatus, Waiting},
    copies::robot,
    error::{AppError, Result},
    vault::Place,
    visits::sha256,
};

const EVERY: Duration = Duration::from_secs(15);
const PULL_EVERY: Duration = Duration::from_secs(5 * 60);
const ACCOUNTS_EVERY: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Debug, Default, Serialize)]
pub struct Activity {
    pub working_on: Option<String>,
    pub failures: BTreeMap<String, String>,
    pub unused: BTreeMap<String, Vec<String>>,
    pub checked_at: Option<u64>,
    pub git: Option<Pulled>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Pulled {
    pub checked_at: u64,
    pub commit: Option<String>,
    pub error: Option<String>,
}

type Retries = BTreeMap<(String, u64), (u32, Instant)>;

#[derive(Default)]
pub struct Deployer {
    pub front: Arc<crate::entry::Front>,
    offline: Mutex<BTreeMap<u64, Instant>>,
    seeding: Arc<Mutex<BTreeSet<(String, u64)>>>,
    drifting: Mutex<BTreeMap<(String, u64), Instant>>,
    retry: Arc<Mutex<Retries>>,
    activity: Mutex<Activity>,
    accounts: Mutex<BTreeMap<String, (String, Instant)>>,
    pub scaler: super::scale::Scaler,
    pub autoscaler: crate::autoscale::Autoscaler,
}

impl Deployer {
    pub fn activity(&self) -> Activity {
        self.activity.lock().unwrap().clone()
    }

    fn working_on(&self, text: Option<String>) {
        self.activity.lock().unwrap().working_on = text;
    }
}

fn client() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 0))
}

pub(super) async fn ask(server: &Server, on: u64, path: &str) -> Result<Value> {
    relayed_json(relayed(server, on, &robot(), client(), "GET", path.to_owned(), None).await?).await
}

async fn send(server: &Server, on: u64, method: &str, path: String, body: Value) -> Result<()> {
    relayed(server, on, &robot(), client(), method, path, Some(body)).await?;
    Ok(())
}

pub async fn world(server: &Server) -> Result<World> {
    let view = server.cluster.view().await?.ok_or(AppError::Api(
        axum::http::StatusCode::NOT_FOUND,
        "no_cluster",
    ))?;
    let state = server.cluster.deploy_state().await.unwrap_or_default();
    let now = Instant::now();
    let mut world = World {
        placed: state.placed,
        retired: state.retired,
        hurry: state.hurry,
        writers: state
            .writers
            .iter()
            .map(|(app, w)| (app.clone(), w.server))
            .collect(),
        ..World::default()
    };
    let leading = server.cluster.leading().await;
    let traffic = server.cluster.traffic_state().await.unwrap_or_default();
    let made = server.cluster.autoscale_state().await.unwrap_or_default();
    let (temporary, mut draining) = (made.temporary(), made.draining());
    if let Some(node) = server
        .cluster
        .maintenance_state()
        .await
        .and_then(|m| m.draining())
    {
        draining.insert(node);
    }
    for listed in &view.servers {
        let Ok(id) = listed.id.parse::<u64>() else {
            continue;
        };
        let up = listed.health == Health::Up;
        let offline_for = {
            let mut offline = server.deployer.offline.lock().unwrap();
            if up {
                offline.remove(&id);
                Duration::ZERO
            } else if leading {
                now - *offline.entry(id).or_insert(now)
            } else {
                offline
                    .get(&id)
                    .map_or(Duration::ZERO, |since| now - *since)
            }
        };
        world.servers.push(Member {
            id,
            name: listed.name.clone(),
            up,
            offline_for,
            primary: listed.primary,
            entry_only: traffic.entries.get(&id).is_some_and(|e| e.only),
            temporary: temporary.contains(&id),
            draining: draining.contains(&id),
        });
    }
    let asked = futures_util::future::join_all(world.servers.iter().filter(|s| s.up).map(|s| {
        let id = s.id;
        async move {
            let apps = ask(server, id, "/api/apps").await;
            let backups = ask(server, id, "/api/backups").await;
            (id, apps, backups)
        }
    }))
    .await;
    for (id, apps, backups) in asked {
        let apps = apps.map_err(|error| {
            tracing::debug!(%error, server = id, "listing apps for a deploy");
            AppError::Api(axum::http::StatusCode::BAD_GATEWAY, "server_unreachable")
        })?;
        world.listed.insert(id);
        let installed = apps
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|app| {
                Some(Installed {
                    name: app["name"].as_str()?.to_owned(),
                    version: app["version"].as_str().map(str::to_owned),
                    settings: serde_json::from_value(app["settings"].clone()).ok(),
                    service: app["service"].as_bool().unwrap_or(false),
                    revision: app["revision"].as_str().map(str::to_owned),
                    status: app["status"].as_str().unwrap_or("unknown").to_owned(),
                })
            })
            .collect();
        world.apps.insert(id, installed);
        for backup in backups
            .ok()
            .as_ref()
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let (Some(app), Some(backup_id)) = (backup["app"].as_str(), backup["id"].as_str())
            else {
                continue;
            };
            world.backups.entry(app.to_owned()).or_default().push(Held {
                server: id,
                id: backup_id.to_owned(),
                created_at: backup["created_at"].as_u64().unwrap_or(0),
            });
        }
    }
    Ok(world)
}

fn hex(text: &str) -> String {
    sha256(text)
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn deployed_commit(state: &DeployState) -> Option<&str> {
    match state.deployed.as_ref().map(|d| &d.origin) {
        Some(Origin::Git { commit }) => Some(commit),
        _ => None,
    }
}

#[derive(Clone, Debug, Default)]
pub struct Secrets {
    pub values: BTreeMap<String, BTreeMap<String, (String, Place)>>,
    pub env: BTreeMap<String, BTreeMap<String, String>>,
    pub accounts: BTreeMap<String, BTreeMap<String, String>>,
    pub locked: bool,
}

impl Secrets {
    pub fn for_app(&self, app: &str) -> BTreeMap<String, String> {
        self.values
            .get(app)
            .into_iter()
            .flatten()
            .map(|(name, (value, _))| (name.clone(), value.clone()))
            .collect()
    }

    fn fill(&self, world: &mut World) {
        world.locked = self.locked;
        world.secrets = self
            .values
            .iter()
            .map(|(app, found)| (app.clone(), found.keys().cloned().collect()))
            .collect();
        world.accounts = self
            .accounts
            .iter()
            .map(|(db, found)| (db.clone(), found.keys().cloned().collect()))
            .collect();
    }
}

pub async fn secrets(server: &Server, spec: &Spec) -> Secrets {
    let mut found = Secrets::default();
    for (app, wanted) in &spec.apps {
        if wanted.secrets.is_empty() {
            continue;
        }
        match server.vaults.resolve(app, &wanted.secrets).await {
            Ok(values) => {
                found.values.insert(app.clone(), values);
            }
            Err(error) => {
                tracing::debug!(%error, app, "reading a service's secrets");
                found.locked = true;
            }
        }
    }
    for db in spec.apps.keys() {
        let logins = spec.logins(db);
        if logins.is_empty() {
            continue;
        }
        let names: Vec<String> = logins
            .keys()
            .map(|l| crate::databases::login_secret(l))
            .collect();
        match server.vaults.resolve(db, &names).await {
            Ok(values) => {
                let passwords = logins
                    .into_keys()
                    .filter_map(|login| {
                        let secret = crate::databases::login_secret(&login);
                        Some((login, values.get(&secret)?.0.clone()))
                    })
                    .collect();
                found.accounts.insert(db.clone(), passwords);
            }
            Err(error) => {
                tracing::debug!(%error, db, "reading database accounts");
                found.locked = true;
            }
        }
    }
    for (app, wanted) in &spec.apps {
        let uses: Option<Vec<_>> = wanted
            .databases
            .iter()
            .map(|(db, grant)| {
                let engine = spec.apps.get(db)?.database.as_ref()?.engine;
                let password = match engine {
                    crate::databases::Engine::Redis => {
                        found.values.get(db)?.get("PASSWORD")?.0.clone()
                    }
                    _ => found.accounts.get(db)?.get(app)?.clone(),
                };
                Some(crate::databases::Use {
                    server: db.clone(),
                    engine,
                    user: app.clone(),
                    database: grant.database.clone(),
                    password,
                })
            })
            .collect();
        if let Some(uses) = uses.filter(|u| !u.is_empty()) {
            found
                .env
                .insert(app.clone(), crate::databases::env_for(&uses));
        }
    }
    found
}

pub async fn set_up_databases(server: &Server, spec: &Spec) -> Result<()> {
    for (app, wanted) in &spec.apps {
        if wanted.database.is_none() {
            continue;
        }
        let mut names = wanted.secrets.clone();
        names.extend(
            spec.logins(app)
                .keys()
                .map(|l| crate::databases::login_secret(l)),
        );
        let have = server.vaults.resolve(app, &names).await?;
        for name in &names {
            if !matches!(have.get(name), Some((_, Place::Service))) {
                server
                    .vaults
                    .set_service_secret(app, name, &crate::databases::password())
                    .await?;
            }
        }
    }
    Ok(())
}

pub fn revisions(spec: &Spec, state: &DeployState, secrets: &Secrets) -> BTreeMap<String, String> {
    revisions_at(spec, deployed_commit(state), secrets)
}

pub fn revisions_at(
    spec: &Spec,
    commit: Option<&str>,
    secrets: &Secrets,
) -> BTreeMap<String, String> {
    spec.apps
        .iter()
        .filter_map(|(name, app)| {
            let base = match &app.source {
                Source::Store(_) => return None,
                Source::Database => hex(&app.database.as_ref()?.compose()),
                Source::Container(container) => {
                    let text = serde_json::to_string(container).ok()?;
                    match container.from_repo() {
                        true => format!("{}-{}", commit?, hex(&text)),
                        false => hex(&text),
                    }
                }
            };
            let env = secrets.env.get(name);
            if app.secrets.is_empty() && env.is_none() {
                return Some((name.clone(), base));
            }
            let have = secrets.for_app(name);
            let values: Vec<String> = app
                .secrets
                .iter()
                .map(|key| format!("{key}={}", have.get(key).map_or("", String::as_str)))
                .chain(
                    env.into_iter()
                        .flatten()
                        .map(|(k, v)| format!("env {k}={v}")),
                )
                .collect();
            Some((name.clone(), format!("{base}-{}", hex(&values.join("\n")))))
        })
        .collect()
}

pub async fn preview(
    server: &Server,
    spec: &Spec,
    commit: Option<&str>,
    state: &DeployState,
) -> Result<(World, super::plan::Plan)> {
    let mut world = world(server).await?;
    let found = secrets(server, spec).await;
    found.fill(&mut world);
    world.retired = state.retiring(&spec.apps.keys().cloned().collect());
    world.revisions = revisions_at(spec, commit, &found);
    let plan = plan(&spec.clone().scaled(&state.scaled), &world);
    Ok((world, plan))
}

async fn changes(
    server: &Server,
    spec: &Spec,
    commit: Option<&str>,
    state: &DeployState,
) -> Vec<String> {
    match preview(server, spec, commit, state).await {
        Ok((world, plan)) => plan.steps.iter().map(|s| s.describe(&world)).collect(),
        Err(_) => Vec::new(),
    }
}

pub async fn release(
    server: &Server,
    source: String,
    spec: &Spec,
    by: String,
    origin: Origin,
    about: About,
) -> Result<()> {
    let state = server.cluster.deploy_state().await.unwrap_or_default();
    let commit = match &origin {
        Origin::Git { commit } => Some(commit.as_str()),
        _ => None,
    };
    let about = About {
        changes: changes(server, spec, commit, &state).await,
        ..about
    };
    server
        .cluster
        .apply_deploy(
            source,
            spec.apps.keys().cloned().collect(),
            by,
            origin,
            about,
        )
        .await
}

pub struct Current {
    pub secrets: Secrets,
    pub spec: Spec,
    pub state: DeployState,
    pub world: World,
    pub plan: Plan,
}

pub async fn current(server: &Server) -> Result<Option<Current>> {
    let Some(state) = server.cluster.deploy_state().await else {
        return Ok(None);
    };
    let spec = match &state.deployed {
        Some(deployed) => parse_toml(&deployed.source)
            .unwrap_or_default()
            .scaled(&state.scaled),
        None if state.retired.is_empty() => return Ok(None),
        None => Spec::default(),
    };
    let mut world = world(server).await?;
    let found = secrets(server, &spec).await;
    found.fill(&mut world);
    world.revisions = revisions(&spec, &state, &found);
    let plan = plan(&spec, &world);
    Ok(Some(Current {
        secrets: found,
        spec,
        state,
        world,
        plan,
    }))
}

struct Catalog(Vec<Value>);

impl Catalog {
    async fn load(server: &Server) -> Result<Self> {
        let bytes = server.cloud.store().await?;
        let parsed: Value = serde_json::from_slice(&bytes).map_err(AppError::internal)?;
        Ok(Self(parsed["apps"].as_array().cloned().unwrap_or_default()))
    }

    fn app(&self, id: &str) -> Result<&Value> {
        self.0
            .iter()
            .find(|app| app["id"] == id)
            .ok_or(AppError::Api(
                axum::http::StatusCode::NOT_FOUND,
                "app_not_found",
            ))
    }
}

fn newest(app: &Value) -> Option<&Value> {
    let versions = app["versions"].as_array()?;
    versions
        .iter()
        .find(|v| v["channel"] == "stable")
        .or_else(|| versions.first())
}

fn digest_of(app: &Value, version: &str) -> Result<String> {
    app["versions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|v| v["version"] == version)
        .and_then(|v| v["digest"].as_str())
        .map(str::to_owned)
        .ok_or(AppError::Api(
            axum::http::StatusCode::BAD_REQUEST,
            "invalid_version",
        ))
}

fn defaults(app: &Value, chosen: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut values = BTreeMap::new();
    for setting in app["settings"].as_array().into_iter().flatten() {
        let Some(id) = setting["id"].as_str() else {
            continue;
        };
        let value = chosen
            .get(id)
            .cloned()
            .or_else(|| setting["default"].as_str().map(str::to_owned))
            .or_else(|| match setting["kind"].as_str() {
                Some("switch") => Some("false".into()),
                Some("choice") => setting["choices"][0]["value"].as_str().map(str::to_owned),
                _ => Some(String::new()),
            });
        if let Some(value) = value {
            values.insert(id.to_owned(), value);
        }
    }
    values
}

fn timezone() -> String {
    std::env::var("TZ")
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/timezone").ok())
        .map(|tz| tz.trim().to_owned())
        .unwrap_or_default()
}

fn repo_ref(state: &DeployState) -> Result<Value> {
    let repo = state
        .git
        .as_ref()
        .ok_or_else(|| AppError::Git("this deploy isn't connected to a repository".into()))?;
    let commit = match state.deployed.as_ref().map(|d| &d.origin) {
        Some(Origin::Git { commit }) => commit.clone(),
        _ => {
            return Err(AppError::Git(
                "the deploy file didn't come from the repository".into(),
            ));
        }
    };
    Ok(json!({ "repo": repo, "commit": commit }))
}

async fn carry_out(server: &Server, now: &Current, step: &Step) -> Result<()> {
    let (spec, world, state) = (&now.spec, &now.world, &now.state);
    let app = step.app();
    let wanted = spec.apps.get(app);
    let catalog = match wanted.map(|w| &w.source) {
        Some(Source::Store(_)) => Some(Catalog::load(server).await?),
        _ => None,
    };
    let store_app = match (wanted.map(|w| &w.source), &catalog) {
        (Some(Source::Store(id)), Some(catalog)) => Some(catalog.app(id)?),
        _ => None,
    };
    let deploy_info = |revision: Option<&String>| -> Result<Value> {
        let wanted = wanted.ok_or_else(|| AppError::internal("not in the deploy"))?;
        let repo = match wanted.from_repo() {
            true => Some(repo_ref(state)?),
            false => None,
        };
        Ok(json!({
            "service": wanted.kind == Kind::Service,
            "revision": revision,
            "repo": repo,
            "container": wanted.container(),
            "database": wanted.database,
            "secrets": now.secrets.for_app(app),
            "env": now.secrets.env.get(app).cloned().unwrap_or_default(),
        }))
    };
    let prepare = |on: u64| async move {
        if wanted.is_some_and(|w| w.from_repo()) {
            let body = repo_ref(state)?;
            send(server, on, "POST", "/api/deploy/checkout".into(), body).await?;
        }
        Ok::<_, AppError>(())
    };
    match step {
        Step::Install { on, version, .. } => {
            let wanted = wanted.ok_or_else(|| AppError::internal("not in the deploy"))?;
            let deploy = deploy_info(world.revisions.get(app))?;
            let body = match (&wanted.source, store_app) {
                (Source::Store(_), Some(store)) => {
                    let version = match version {
                        Some(version) => version.clone(),
                        None => newest(store)
                            .and_then(|v| v["version"].as_str())
                            .ok_or_else(|| AppError::internal("the store app has no versions"))?
                            .to_owned(),
                    };
                    json!({
                        "name": app,
                        "compose": store["compose"],
                        "local": wanted.local || store["home_network"].as_bool().unwrap_or(false),
                        "embed": wanted.embed || store["embed"].as_bool().unwrap_or(false),
                        "screen": store["screen"],
                        "version": version,
                        "digest": digest_of(store, &version)?,
                        "timezone": timezone(),
                        "web_port": store["web_port"],
                        "settings": defaults(store, &wanted.settings),
                        "deploy": deploy,
                    })
                }
                (Source::Container(_) | Source::Database, _) => json!({
                    "name": app,
                    "local": wanted.local,
                    "embed": wanted.embed,
                    "deploy": deploy,
                }),
                _ => return Err(AppError::internal("the store app is missing")),
            };
            send(server, *on, "POST", "/api/apps".into(), body).await?;
            placed(server, world, app, &[*on], &[]).await
        }
        Step::Update { on, revision, .. } => {
            let mut body = deploy_info(world.revisions.get(app))?;
            if revision.is_none() {
                body["repo"] = Value::Null;
                body["container"] = Value::Null;
                body["database"] = Value::Null;
                body["secrets"] = json!({});
                body["env"] = json!({});
            }
            send(server, *on, "PUT", format!("/api/apps/{app}/deploy"), body).await
        }
        Step::Start { on, .. } => {
            send(
                server,
                *on,
                "POST",
                format!("/api/apps/{app}/start"),
                json!({}),
            )
            .await
        }
        Step::Upgrade { on, to, .. } => {
            let store = store_app.ok_or_else(|| AppError::internal("not a store app"))?;
            let have = installed_settings(world, *on, app);
            let body = json!({
                "compose": store["compose"],
                "version": to,
                "digest": digest_of(store, to)?,
                "timezone": timezone(),
                "settings": defaults(store, &have),
            });
            send(server, *on, "PUT", format!("/api/apps/{app}/version"), body).await
        }
        Step::Configure { on, settings, .. } => {
            let store = store_app.ok_or_else(|| AppError::internal("not a store app"))?;
            let body = json!({
                "compose": store["compose"],
                "timezone": timezone(),
                "settings": defaults(store, settings),
            });
            send(
                server,
                *on,
                "PUT",
                format!("/api/apps/{app}/settings"),
                body,
            )
            .await
        }
        Step::Move { from, to, .. } => {
            prepare(*to).await?;
            let body = json!({ "from": from.to_string() });
            send(
                server,
                *to,
                "POST",
                format!("/api/apps/{app}/move-here"),
                body,
            )
            .await?;
            placed(server, world, app, &[*to], &[*from]).await
        }
        Step::Restore {
            on, lost, backup, ..
        } => {
            prepare(*on).await?;
            let path = format!("/api/apps/{app}/backups/{backup}/restore");
            send(server, *on, "POST", path, json!({})).await?;
            placed(server, world, app, &[*on], &[*lost]).await
        }
        Step::Remove { on, .. } => {
            let body = json!({ "delete_volumes": false });
            send(server, *on, "DELETE", format!("/api/apps/{app}"), body).await?;
            placed(server, world, app, &[], &[*on]).await?;
            let elsewhere = world
                .apps
                .iter()
                .any(|(server_id, apps)| server_id != on && apps.iter().any(|a| a.name == app));
            if world.retired.contains(app) && !elsewhere {
                server.cluster.done_retiring(app).await?;
            }
            Ok(())
        }
    }
}

fn installed_settings(world: &World, on: u64, app: &str) -> BTreeMap<String, String> {
    world
        .apps
        .get(&on)
        .and_then(|apps| apps.iter().find(|a| a.name == app))
        .and_then(|a| a.settings.clone())
        .unwrap_or_default()
}

async fn placed(
    server: &Server,
    world: &World,
    app: &str,
    add: &[u64],
    drop: &[u64],
) -> Result<()> {
    let fresh = server
        .cluster
        .deploy_state()
        .await
        .and_then(|state| state.placed.get(app).cloned());
    let mut servers: BTreeSet<u64> = fresh.unwrap_or_else(|| {
        world
            .apps
            .iter()
            .filter(|(_, apps)| apps.iter().any(|a| a.name == app))
            .map(|(id, _)| *id)
            .collect()
    });
    servers.extend(add);
    for id in drop {
        servers.remove(id);
    }
    server.cluster.note_placed(app, servers).await
}

async fn read_commit(
    server: &Server,
    repo: &crate::deploy::git::Repo,
    head: &str,
) -> Result<(String, Spec)> {
    let git = Git::new(&server.apps, &server.data_dir);
    let checkout = git.checkout(repo, head).await?;
    let source = tokio::fs::read_to_string(checkout.join(&repo.path))
        .await
        .map_err(|_| AppError::Git(format!("there's no {} in the repository", repo.path)))?;
    let spec = parse_toml(&source).map_err(|problems| {
        let first = problems.first().map_or_else(String::new, |p| match &p.app {
            Some(app) => format!("{app}: {}", p.message),
            None => p.message.clone(),
        });
        AppError::Git(format!("{} has problems. {first}", repo.path))
    })?;
    for (app, wanted) in &spec.apps {
        for file in wanted
            .container()
            .map(|c| c.repo_paths())
            .unwrap_or_default()
        {
            if !tokio::fs::try_exists(checkout.join(&file)).await? {
                return Err(AppError::Git(format!(
                    "{app} uses {file}, which isn't in the repository"
                )));
            }
        }
    }
    Ok((source, spec))
}

pub async fn pull(server: &Server, force: bool) -> Result<Option<String>> {
    let state = server.cluster.deploy_state().await.unwrap_or_default();
    let Some(repo) = state.git.clone() else {
        return Ok(None);
    };
    let result = async {
        let git = Git::new(&server.apps, &server.data_dir);
        let head = git.head(&repo).await?;
        let current = deployed_commit(&state);
        let known = current == Some(head.as_str())
            || state.skipped.as_deref() == Some(head.as_str())
            || state.waiting.as_ref().is_some_and(|w| w.commit == head);
        if known && !force {
            return Ok(head);
        }
        let (source, spec) = read_commit(server, &repo, &head).await?;
        if current == Some(head.as_str()) {
            return Ok(head);
        }
        let (title, author) = git
            .describe(&repo, &head)
            .await
            .unwrap_or_else(|_| (format!("Commit {}", &head[..7]), None));
        if state.approve || state.held {
            if !state.waiting.as_ref().is_some_and(|w| w.commit == head) {
                server
                    .cluster
                    .deploy_change(DeployChange::Waiting(Some(Waiting {
                        commit: head.clone(),
                        title,
                        author,
                        source,
                        at: crate::now(),
                    })))
                    .await?;
            }
            return Ok(head);
        }
        release(
            server,
            source,
            &spec,
            "git".into(),
            Origin::Git {
                commit: head.clone(),
            },
            About {
                title,
                author,
                changes: Vec::new(),
                rollback_of: None,
                hold: false,
            },
        )
        .await?;
        Ok(head)
    }
    .await;
    let mut activity = server.deployer.activity.lock().unwrap();
    activity.git = Some(Pulled {
        checked_at: crate::now(),
        commit: result.as_ref().ok().cloned(),
        error: result.as_ref().err().map(ToString::to_string),
    });
    result.map(Some)
}

pub async fn approve(server: &Server, by: String) -> Result<()> {
    let state = server.cluster.deploy_state().await.unwrap_or_default();
    let waiting = state.waiting.clone().ok_or(AppError::Api(
        axum::http::StatusCode::CONFLICT,
        "nothing_waiting",
    ))?;
    let spec = parse_toml(&waiting.source)
        .map_err(|_| AppError::Git("the deploy file has problems".into()))?;
    release(
        server,
        waiting.source,
        &spec,
        by,
        Origin::Git {
            commit: waiting.commit,
        },
        About {
            title: waiting.title,
            author: waiting.author,
            changes: Vec::new(),
            rollback_of: None,
            hold: false,
        },
    )
    .await
}

pub async fn rollback(server: &Server, id: u64, by: String) -> Result<()> {
    let state = server.cluster.deploy_state().await.unwrap_or_default();
    let target = state
        .history
        .iter()
        .find(|r| r.id == id)
        .cloned()
        .ok_or(AppError::Api(
            axum::http::StatusCode::NOT_FOUND,
            "release_not_found",
        ))?;
    let from_git = matches!(target.origin, Origin::Git { .. });
    if from_git != state.git.is_some() {
        return Err(AppError::Api(
            axum::http::StatusCode::CONFLICT,
            "rollback_other_source",
        ));
    }
    let spec = parse_toml(&target.source)
        .map_err(|_| AppError::internal("an old deploy file has problems"))?;
    release(
        server,
        target.source,
        &spec,
        by,
        target.origin,
        About {
            title: target.title,
            author: target.author,
            changes: Vec::new(),
            rollback_of: Some(id),
            hold: from_git,
        },
    )
    .await
}

pub async fn keep_deployed(server: Arc<Server>) {
    let mut tick = interval(EVERY);
    let mut pulled: Option<Instant> = None;
    loop {
        tick.tick().await;
        if !server.cluster.leading().await {
            pulled = None;
            continue;
        }
        if pulled.is_none_or(|at| at.elapsed() >= PULL_EVERY) {
            pulled = Some(Instant::now());
            if let Err(error) = pull(&server, false).await {
                tracing::warn!(%error, "checking the deploy repository");
            }
        }
        if let Err(error) = round(&server).await {
            tracing::warn!(%error, "keeping apps as deployed");
        }
    }
}

pub async fn round(server: &Arc<Server>) -> Result<()> {
    if let Some(deployed) = server
        .cluster
        .deploy_state()
        .await
        .and_then(|state| state.deployed)
        && let Ok(spec) = parse_toml(&deployed.source)
        && let Err(error) = set_up_databases(server, &spec).await
    {
        tracing::debug!(%error, "setting up database passwords");
    }
    let Some(mut now) = current(server).await? else {
        server.deployer.activity.lock().unwrap().failures.clear();
        return Ok(());
    };
    {
        let mut activity = server.deployer.activity.lock().unwrap();
        activity.checked_at = Some(crate::now());
        activity
            .failures
            .retain(|app, _| now.plan.steps.iter().any(|s| s.app() == app));
    }
    let watched: Vec<String> = now
        .spec
        .apps
        .keys()
        .chain(now.world.retired.iter())
        .cloned()
        .collect();
    let mut noted = false;
    for app in watched {
        let seen: BTreeSet<u64> = super::plan::holders(&now.world, &app)
            .iter()
            .map(|s| s.id)
            .collect();
        let before = now.world.placed.get(&app).cloned().unwrap_or_default();
        let mut still: BTreeSet<u64> = before.intersection(&seen).copied().collect();
        let copies = now.spec.apps.get(&app).map_or(0, super::AppSpec::running);
        for id in &seen {
            if still.len() >= copies {
                break;
            }
            still.insert(*id);
        }
        let placed = if still.is_empty() { seen } else { still };
        if placed != before {
            server.cluster.note_placed(&app, placed.clone()).await?;
            now.world.placed.insert(app, placed);
            noted = true;
        }
    }
    if noted {
        now.plan = plan(&now.spec, &now.world);
    }
    for app in now.state.hurry.clone() {
        let lost = super::plan::holders(&now.world, &app).iter().any(|s| !s.up);
        if !lost || !now.spec.apps.contains_key(&app) {
            server
                .cluster
                .deploy_change(DeployChange::Hurry { app, on: false })
                .await?;
        }
    }
    for app in now.spec.apps.keys() {
        let Some(holder) = super::plan::holders(&now.world, app)
            .into_iter()
            .find(|s| s.up && now.world.listed.contains(&s.id))
        else {
            continue;
        };
        let Ok(found) = ask(server, holder.id, &format!("/api/apps/{app}/mesh")).await else {
            continue;
        };
        let ports: Vec<u16> = serde_json::from_value(found).unwrap_or_default();
        let known = now.state.ports.get(app).cloned().unwrap_or_default();
        if !ports.is_empty() && ports != known {
            server
                .cluster
                .deploy_change(DeployChange::Ports {
                    app: app.clone(),
                    ports,
                })
                .await?;
        }
    }
    if let Err(error) = super::scale::adjust(server, &now).await {
        tracing::warn!(%error, "scaling apps");
    }
    crate::autoscale::adjust(server, &now).await;
    if let Err(error) = keep_writers(server, &now).await {
        tracing::debug!(%error, "keeping database writers");
    }
    keep_accounts(server, &now).await;
    let blocked: Vec<String> = now
        .spec
        .apps
        .iter()
        .filter_map(|(app, wanted)| {
            let missing: Vec<&str> = wanted
                .secrets
                .iter()
                .filter(|key| {
                    !now.world
                        .secrets
                        .get(app)
                        .is_some_and(|have| have.contains(*key))
                })
                .map(String::as_str)
                .collect();
            (!missing.is_empty()).then(|| format!("{app} needs {}", missing.join(", ")))
        })
        .collect();
    let mut failed: BTreeSet<String> = BTreeSet::new();
    for step in now.plan.steps.clone() {
        if failed.contains(step.app()) || !server.cluster.leading().await {
            continue;
        }
        let text = step.describe(&now.world);
        tracing::info!(step = text, "deploying");
        server.deployer.working_on(Some(text.clone()));
        let result = carry_out(server, &now, &step).await;
        server.deployer.working_on(None);
        {
            let mut activity = server.deployer.activity.lock().unwrap();
            match result {
                Ok(()) => {
                    activity.failures.remove(step.app());
                }
                Err(error) => {
                    tracing::warn!(%error, step = text, "a deploy step failed");
                    activity
                        .failures
                        .insert(step.app().to_owned(), format!("{text}: {error}"));
                    failed.insert(step.app().to_owned());
                }
            }
        }
        sleep(Duration::from_millis(200)).await;
    }
    if let Some(live) = now.state.live() {
        let error = server
            .deployer
            .activity
            .lock()
            .unwrap()
            .failures
            .values()
            .next()
            .cloned()
            .or_else(|| blocked.first().cloned());
        let settled = now.plan.steps.is_empty() && error.is_none();
        match (live.status, error) {
            (ReleaseStatus::Deploying | ReleaseStatus::Failed, None) if settled => {
                server.cluster.finish_release(live.id, None).await?;
            }
            (ReleaseStatus::Deploying, Some(error))
                if !failed.is_empty() || now.plan.steps.is_empty() =>
            {
                server.cluster.finish_release(live.id, Some(error)).await?;
            }
            _ => {}
        }
    }
    Ok(())
}

const DRIFT: Duration = Duration::from_secs(45);
const RETRY_CAP: Duration = Duration::from_secs(30 * 60);

async fn database_roles(
    server: &Server,
    world: &World,
    app: &str,
) -> BTreeMap<u64, crate::databases::Stats> {
    let up: Vec<u64> = super::plan::holders(world, app)
        .iter()
        .filter(|s| s.up && world.listed.contains(&s.id))
        .map(|s| s.id)
        .collect();
    let read = futures_util::future::join_all(up.iter().map(|id| async move {
        let found = ask(server, *id, &format!("/api/apps/{app}/database"))
            .await
            .ok()?;
        let stats = serde_json::from_value(found["stats"].clone()).ok()?;
        Some((*id, stats))
    }))
    .await;
    read.into_iter().flatten().collect()
}

async fn role(server: &Server, on: u64, app: &str, action: &str, body: Value) -> Result<()> {
    send(
        server,
        on,
        "POST",
        format!("/api/apps/{app}/database/{action}"),
        body,
    )
    .await
}

async fn set_writer(server: &Server, app: &str, to: u64, from: Option<u64>) -> Result<()> {
    server
        .cluster
        .deploy_change(DeployChange::Writer {
            app: app.to_owned(),
            writer: Some(crate::cluster::Writer {
                server: to,
                since: crate::now(),
                took_over_from: from,
            }),
        })
        .await
}

async fn keep_accounts(server: &Server, now: &Current) {
    use crate::databases::{
        Engine,
        accounts::{Login, Wanted},
    };
    let empty = BTreeMap::new();
    for (db, spec) in &now.spec.apps {
        if spec
            .database
            .as_ref()
            .is_none_or(|d| d.engine == Engine::Redis)
        {
            continue;
        }
        let Some(writer) = now.state.writers.get(db).map(|w| w.server) else {
            continue;
        };
        let up = super::plan::holders(&now.world, db)
            .iter()
            .any(|s| s.id == writer && s.up);
        if !up || now.secrets.locked {
            continue;
        }
        let passwords = now.secrets.accounts.get(db).unwrap_or(&empty);
        let grants = now.spec.logins(db);
        let logins: Option<Vec<Login>> = grants
            .iter()
            .map(|(name, grant)| {
                Some(Login {
                    password: passwords.get(name)?.clone(),
                    name: name.clone(),
                    database: grant.database.clone(),
                    access: grant.access,
                })
            })
            .collect();
        let Some(logins) = logins else {
            continue;
        };
        let wanted = Wanted {
            databases: grants.values().map(|g| g.database.clone()).collect(),
            logins,
        };
        let key = format!(
            "{writer}-{}",
            hex(&serde_json::to_string(&wanted).unwrap_or_default())
        );
        let fresh = server
            .deployer
            .accounts
            .lock()
            .unwrap()
            .get(db)
            .is_some_and(|(done, at)| *done == key && at.elapsed() < ACCOUNTS_EVERY);
        if fresh {
            continue;
        }
        let path = format!("/api/apps/{db}/database/accounts");
        let body = serde_json::to_value(&wanted).unwrap_or_default();
        let asked = relayed(server, writer, &robot(), client(), "POST", path, Some(body)).await;
        let answer = match asked {
            Ok(response) => relayed_json(response).await,
            Err(error) => Err(error),
        };
        match answer {
            Ok(answer) => {
                let unused: Vec<String> =
                    serde_json::from_value(answer["unused"].clone()).unwrap_or_default();
                server
                    .deployer
                    .accounts
                    .lock()
                    .unwrap()
                    .insert(db.clone(), (key, Instant::now()));
                let mut activity = server.deployer.activity.lock().unwrap();
                if unused.is_empty() {
                    activity.unused.remove(db);
                } else {
                    activity.unused.insert(db.clone(), unused);
                }
            }
            Err(error) => tracing::warn!(%error, db, "setting up database logins"),
        }
    }
    let mut activity = server.deployer.activity.lock().unwrap();
    activity
        .unused
        .retain(|db, _| now.spec.apps.contains_key(db));
}

async fn keep_writers(server: &Arc<Server>, now: &Current) -> Result<()> {
    for (app, wanted) in &now.spec.apps {
        if wanted.database.is_none() {
            continue;
        }
        let holders = super::plan::holders(&now.world, app);
        let roles = database_roles(server, &now.world, app).await;
        let current = now
            .state
            .writers
            .get(app)
            .and_then(|w| holders.iter().find(|s| s.id == w.server).map(|s| (w, *s)));
        let Some((writer, at)) = current else {
            let pick = roles
                .iter()
                .find(|(_, s)| !s.standby)
                .or_else(|| roles.iter().next());
            if let Some((id, stats)) = pick {
                if stats.standby {
                    role(server, *id, app, "promote", json!({})).await?;
                }
                set_writer(server, app, *id, None).await?;
            }
            continue;
        };
        if !at.up {
            let due = now.state.hurry.contains(app)
                || wanted
                    .heal_after
                    .is_some_and(|after| at.offline_for >= after);
            if !due || wanted.running() < 2 {
                continue;
            }
            let Some((id, _)) = roles.iter().find(|(_, s)| s.standby) else {
                continue;
            };
            tracing::warn!(app, from = at.id, to = id, "a standby is taking over");
            role(server, *id, app, "promote", json!({})).await?;
            set_writer(server, app, *id, Some(writer.server)).await?;
            continue;
        }
        let Some(writing) = roles.get(&at.id) else {
            continue;
        };
        if writing.standby {
            role(server, at.id, app, "promote", json!({})).await?;
            continue;
        }
        for (id, stats) in &roles {
            if *id == at.id {
                continue;
            }
            let key = (app.clone(), *id);
            let healthy = stats.standby && stats.following;
            let drifted = {
                let mut drifting = server.deployer.drifting.lock().unwrap();
                if healthy {
                    drifting.remove(&key);
                    false
                } else {
                    let since = *drifting.entry(key.clone()).or_insert_with(Instant::now);
                    !stats.standby || since.elapsed() >= DRIFT
                }
            };
            let waiting = server
                .deployer
                .retry
                .lock()
                .unwrap()
                .get(&key)
                .is_some_and(|(_, after)| Instant::now() < *after);
            if !drifted || waiting || !server.deployer.seeding.lock().unwrap().insert(key.clone()) {
                continue;
            }
            let (server, app, writer, seeding) = (
                server.clone(),
                app.clone(),
                at.id,
                server.deployer.seeding.clone(),
            );
            let follower = *id;
            tokio::spawn(async move {
                let result = async {
                    role(&server, writer, &app, "prepare", json!({})).await?;
                    role(
                        &server,
                        follower,
                        &app,
                        "follow",
                        json!({ "host": crate::databases::address(&app), "server_id": follower }),
                    )
                    .await
                }
                .await;
                {
                    let mut retry = server.deployer.retry.lock().unwrap();
                    match result {
                        Ok(()) => {
                            retry.remove(&(app.clone(), follower));
                        }
                        Err(error) => {
                            tracing::warn!(%error, app, server = follower, "making a standby");
                            let tries =
                                retry.get(&(app.clone(), follower)).map_or(0, |(n, _)| *n) + 1;
                            let wait =
                                Duration::from_secs(30 * 2u64.pow(tries.min(6))).min(RETRY_CAP);
                            retry.insert((app.clone(), follower), (tries, Instant::now() + wait));
                        }
                    }
                }
                server
                    .deployer
                    .drifting
                    .lock()
                    .unwrap()
                    .remove(&(app.clone(), follower));
                seeding.lock().unwrap().remove(&(app, follower));
            });
        }
    }
    Ok(())
}

pub async fn switch_writer(server: &Server, app: &str, to: u64) -> Result<()> {
    let state = server.cluster.deploy_state().await.unwrap_or_default();
    let writer = state.writers.get(app).ok_or(AppError::Api(
        axum::http::StatusCode::CONFLICT,
        "no_standby",
    ))?;
    if writer.server == to {
        return Ok(());
    }
    let world = world(server).await?;
    let roles = database_roles(server, &world, app).await;
    if !roles.get(&to).is_some_and(|s| s.standby && s.following) {
        return Err(AppError::Api(
            axum::http::StatusCode::CONFLICT,
            "standby_not_ready",
        ));
    }
    let from = writer.server;
    let up = world.servers.iter().any(|s| s.id == from && s.up);
    if up {
        send(
            server,
            from,
            "POST",
            format!("/api/apps/{app}/stop"),
            json!({}),
        )
        .await?;
        sleep(Duration::from_secs(2)).await;
    }
    role(server, to, app, "promote", json!({})).await?;
    set_writer(server, app, to, None).await?;
    if up {
        send(
            server,
            from,
            "POST",
            format!("/api/apps/{app}/start"),
            json!({}),
        )
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_store_installs_like_the_app_store_does() {
        let app = json!({
            "versions": [
                { "version": "2.0-beta", "digest": "sha256:b", "channel": "beta" },
                { "version": "1.9", "digest": "sha256:a", "channel": "stable" },
            ],
            "settings": [
                { "id": "NAME", "kind": "text", "default": "home" },
                { "id": "FAST", "kind": "switch" },
                { "id": "MODE", "kind": "choice", "choices": [{ "value": "lite" }, { "value": "full" }] },
                { "id": "KEY", "kind": "text" },
            ],
        });
        assert_eq!(newest(&app).unwrap()["version"], "1.9");
        assert_eq!(digest_of(&app, "2.0-beta").unwrap(), "sha256:b");
        assert!(digest_of(&app, "3.0").is_err());
        let chosen = BTreeMap::from([("KEY".to_owned(), "secret".to_owned())]);
        let values = defaults(&app, &chosen);
        assert_eq!(values["NAME"], "home");
        assert_eq!(values["FAST"], "false");
        assert_eq!(values["MODE"], "lite");
        assert_eq!(values["KEY"], "secret");
    }
}
