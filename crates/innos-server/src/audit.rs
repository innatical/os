use innos::{
    api::Asked,
    auth,
    error::Result,
    store::{Store, User},
};
use serde::{Deserialize, Serialize};

const KEEP_FOR: i64 = 90 * 24 * 3600;
const KEEP_AT_MOST: i64 = 100_000;
const PRUNE_EVERY: i64 = 500;
pub const PAGE: u32 = 200;
const ORGANIZATION_ROLE: &str = "Changed an organization role's roles";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, sqlx::FromRow)]
pub struct Entry {
    pub at: i64,
    pub who: String,
    pub token: bool,
    pub action: String,
    pub target: String,
    pub result: String,
    pub address: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Search {
    pub who: Option<String>,
    /// Only entries at or before this moment.
    pub until: Option<i64>,
    pub limit: Option<u32>,
}

impl Search {
    pub fn limit(&self) -> u32 {
        self.limit.unwrap_or(PAGE).clamp(1, 1000)
    }
}

fn result(status: u16) -> &'static str {
    match status {
        100..=399 => "done",
        401 | 403 => "refused",
        _ => "failed",
    }
}

/// What a request did and to what, or None for ones that aren't worth keeping.
fn describe(method: &str, path: &str) -> Option<(String, String)> {
    let mut parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    if parts.first() == Some(&"api") {
        parts.remove(0);
    }
    if parts.first() == Some(&"v1") {
        parts.remove(0);
    }
    if let ["servers", _, rest @ ..] = parts.as_slice()
        && !rest.is_empty()
    {
        parts = rest.to_vec();
    }
    let found = |action: &str, target: &str| Some((action.to_owned(), target.to_owned()));
    match (method, parts.as_slice()) {
        ("POST", ["login"]) => found("Signed in", ""),
        ("PUT", ["account", "password"]) => found("Changed their password", ""),
        ("DELETE", ["account", "sessions"]) => found("Signed out their other devices", ""),
        ("DELETE", ["account", "sessions", _]) => found("Signed out one of their devices", ""),
        ("DELETE", ["account", "innatical-id"]) => found("Unlinked their innaticalID", ""),
        ("GET", ["deploy", "databases", name, "connection"]) => found("Read a database password", name),
        ("GET", ["deploy", "databases", name, "logins", login]) => {
            found("Read a login's password", &format!("{login} in {name}"))
        }
        ("GET", ["cluster", "token"]) => found("Read the cluster token", ""),
        ("GET", ["metrics", "token"]) => found("Read the metrics token", ""),
        ("GET", ["backups", "offsite", "recovery-key"]) => found("Read the recovery key", ""),
        ("POST", ["backups", "offsite", "restore-cluster"]) => found("Brought a cluster back", ""),
        ("GET", ["services", name, "backups", _, "files", ..]) => found("Read files in a backup", name),
        ("GET", ["services", name, "database", "tables"]) => found("Listed a database's tables", name),
        ("GET", ["secrets", vault, _]) => found("Read a secret", vault),
        ("GET" | "HEAD" | "OPTIONS", _) => None,
        (
            _,
            [
                "windows" | "home" | "look" | "wallpaper" | "keyring" | "locked" | "desktop" | "logout"
                | "status" | "search",
                ..,
            ]
            | ["terminals", "ticket" | "exec"]
            | ["native", _, _, ..]
            | ["deploy" | "dev", .., "plan"],
        ) => None,
        ("PUT", ["deploy"] | ["dev", "deploy"]) => found("Deployed the cluster file", ""),
        ("DELETE", ["deploy"]) => found("Stopped deploying", ""),
        ("PUT", ["dev", "projects", name] | ["projects", name]) => found("Deployed", name),
        ("POST", ["jobs", job, "runs"]) => found("Ran a job", job),
        ("DELETE", ["jobs", job, "runs", _]) => found("Stopped a job's run", job),
        ("DELETE", ["dev", "projects", name]) => found("Removed a project", name),
        ("POST", ["deploy", "rollback"]) => found("Rolled back", ""),
        ("POST", ["deploy", "approve"]) => found("Approved a deploy", ""),
        ("POST", ["deploy", "jobs", job, "run"]) => found("Ran a job", job),
        ("POST", ["deploy", "databases", name, "switch"]) => found("Switched the writer", name),
        ("PUT", ["deploy", "services", service, "secrets", name]) => {
            found("Set a secret", &format!("{name} for {service}"))
        }
        ("DELETE", ["deploy", "services", service, "secrets", name]) => {
            found("Removed a secret", &format!("{name} for {service}"))
        }
        ("PUT", ["deploy", "projects", project, "secrets", name]) => {
            found("Set a secret", &format!("{name} for the {project} project"))
        }
        ("DELETE", ["deploy", "projects", project, "secrets", name]) => {
            found("Removed a secret", &format!("{name} for the {project} project"))
        }
        ("POST", ["services", name, "database", "query"]) => found("Ran a query", name),
        ("POST", ["services", name, "database", "rewind"]) => found("Rewound a database", name),
        ("POST", ["services", name, "backups", _, "restore"]) => found("Restored a backup", name),
        ("DELETE", ["services", name, "backups", _]) => found("Deleted a backup", name),
        ("POST", ["services", name, "backups"]) => found("Made a backup", name),
        ("POST", ["services", name, action @ ("start" | "stop" | "restart")]) => found(
            match *action {
                "start" => "Started a service",
                "stop" => "Stopped a service",
                _ => "Restarted a service",
            },
            name,
        ),
        ("POST", ["services"]) => found("Installed a service", ""),
        ("DELETE", ["services", name]) => found("Removed a service", name),
        ("POST", ["people"]) => found("Added someone", ""),
        ("PUT", ["people", id]) => found("Changed someone's account type", id),
        ("PUT", ["people", id, "roles"]) => found("Changed someone's roles", id),
        ("DELETE", ["people", id]) => found("Removed someone", id),
        ("PUT", ["roles", "organization", id]) => found(ORGANIZATION_ROLE, id),
        ("PUT", ["roles", name]) => found("Saved a role", name),
        ("DELETE", ["roles", name]) => found("Deleted a role", name),
        ("POST", ["dev", "tokens"]) => found("Made a token", ""),
        ("DELETE", ["dev", "tokens", id]) => found("Deleted a token", id),
        ("POST", ["terminals"]) => found("Opened a terminal", ""),
        ("POST", ["cluster", "servers"]) => found("Added a server", ""),
        ("DELETE", ["cluster", "servers", id]) => found("Removed a server", id),
        ("PUT", ["cluster", "servers", id, "empty"]) => found("Changed whether a server is emptied", id),
        ("POST", ["system", "packages", "reboot"]) => found("Restarted a server", ""),
        _ => found(method, &parts.join("/")),
    }
}

/// The server a request was passed on to.
fn passed_to(path: &str) -> Option<&str> {
    let rest = path.trim_start_matches("/api").strip_prefix("/servers/")?;
    rest.split_once('/').map(|(server, _)| server)
}

pub async fn asked(store: &Store, asked: Asked) {
    let Some((action, mut target)) = describe(&asked.method, &asked.path) else {
        return;
    };
    let who = match (&asked.who, asked.tried) {
        (Some(user), _) => user.username.clone(),
        (None, Some(tried)) => tried,
        (None, None) => return,
    };
    if action == ORGANIZATION_ROLE
        && let Ok(Some(name)) = crate::orgs::role_name(store, &target).await
    {
        target = name;
    }
    if let Some(server) = passed_to(&asked.path) {
        let space = if target.is_empty() { "" } else { " " };
        target = format!("{target}{space}on server {server}");
    }
    let entry = Entry {
        at: 0,
        who,
        token: asked.who.as_ref().is_some_and(auth::is_token),
        action,
        target,
        result: result(asked.status).to_owned(),
        address: asked.from,
    };
    keep(store, entry).await;
}

pub async fn did(store: &Store, user: &User, action: &str, target: String) {
    let entry = Entry {
        at: 0,
        who: user.username.clone(),
        token: auth::is_token(user),
        action: action.to_owned(),
        target,
        result: "done".into(),
        address: None,
    };
    keep(store, entry).await;
}

async fn keep(store: &Store, entry: Entry) {
    if let Err(error) = write(store, entry).await {
        tracing::error!(%error, "writing to the audit log");
    }
}

async fn write(store: &Store, entry: Entry) -> Result<()> {
    let pool = store.pool();
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO audit (at, who, token, action, target, result, address)
         VALUES (unixepoch(), $1, $2, $3, $4, $5, $6) RETURNING id",
    )
    .bind(&entry.who)
    .bind(entry.token)
    .bind(&entry.action)
    .bind(entry.target.chars().take(300).collect::<String>())
    .bind(&entry.result)
    .bind(&entry.address)
    .fetch_one(&pool)
    .await?;
    if id % PRUNE_EVERY == 0 {
        sqlx::query("DELETE FROM audit WHERE at < unixepoch() - $1 OR id <= $2")
            .bind(KEEP_FOR)
            .bind(id - KEEP_AT_MOST)
            .execute(&pool)
            .await?;
    }
    Ok(())
}

pub async fn list(store: &Store, search: &Search) -> Result<Vec<Entry>> {
    Ok(sqlx::query_as(
        "SELECT at, who, token, action, target, result, address FROM audit
         WHERE at > unixepoch() - $1
           AND ($2 IS NULL OR who = $2 COLLATE NOCASE)
           AND ($3 IS NULL OR at <= $3)
         ORDER BY id DESC LIMIT $4",
    )
    .bind(KEEP_FOR)
    .bind(&search.who)
    .bind(search.until)
    .bind(search.limit())
    .fetch_all(&store.pool())
    .await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(method: &str, path: &str) -> Option<String> {
        describe(method, path).map(|(action, target)| format!("{action}|{target}"))
    }

    #[test]
    fn says_what_a_request_did() {
        assert_eq!(
            words("PUT", "/deploy/services/api/secrets/KEY").as_deref(),
            Some("Set a secret|KEY for api")
        );
        assert_eq!(
            words("POST", "/api/servers/12/services/api/restart").as_deref(),
            Some("Restarted a service|api")
        );
        assert_eq!(passed_to("/api/servers/12/services/api/restart"), Some("12"));
        assert_eq!(passed_to("/api/services/api/restart"), None);
        assert_eq!(
            words("GET", "/deploy/databases/main/connection").as_deref(),
            Some("Read a database password|main")
        );
        assert_eq!(
            words("PUT", "/something/new").as_deref(),
            Some("PUT|something/new")
        );
    }

    #[test]
    fn leaves_out_what_nobody_needs() {
        for (method, path) in [
            ("GET", "/services"),
            ("PUT", "/windows"),
            ("POST", "/deploy/plan"),
            ("POST", "/dev/projects/shop/plan"),
            ("POST", "/terminals/ticket"),
        ] {
            assert_eq!(words(method, path), None, "{method} {path}");
        }
    }
}
