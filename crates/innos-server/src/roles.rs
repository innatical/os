use std::collections::{BTreeMap, BTreeSet};

use axum::http::StatusCode;
use innos::{
    auth::{self, ADMIN, LIMITED},
    error::{AppError, Result},
    roles::{Caller, Permission, Reach},
    store::{Store, User},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    orgs,
    store::{BY_ROLES, DevToken, Hosting as _},
};

const MAX_ROLES: usize = 100;
const MAX_GRANTS: usize = 100;
const RESERVED: [&str; 3] = [ADMIN, auth::STANDARD, LIMITED];

use Permission::{
    Backups, Deploy, Exec, Logs, Operate, People, Query, Restore, Reveal, Secrets, See, Servers,
    Traffic,
};

pub const BUILT_IN: [(&str, &str, &[Permission]); 3] = [
    ("viewer", "Sees everything and reads logs.", &[See, Logs]),
    (
        "developer",
        "Deploys, restarts services and sets secrets.",
        &[See, Logs, Deploy, Operate, Secrets],
    ),
    (
        "operator",
        "Runs the cluster day to day, including databases, backups and updates.",
        &[
            See, Logs, Deploy, Operate, Secrets, Reveal, Query, Backups, Restore, Exec, Traffic,
            Servers,
        ],
    ),
];

/// What developer tokens from before there were roles can do.
const CLUSTER_TOKEN: [Permission; 5] = [See, Logs, Deploy, Secrets, Reveal];
const PROJECT_TOKEN: [Permission; 3] = [See, Deploy, Secrets];

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Role {
    pub name: String,
    pub permissions: BTreeSet<Permission>,
    pub note: String,
    pub built_in: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, sqlx::FromRow)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    pub role: String,
    #[serde(default)]
    pub project: Option<String>,
}

fn invalid(code: &'static str) -> AppError {
    AppError::Api(StatusCode::BAD_REQUEST, code)
}

/// How a person or token is named in the grants.
pub fn subject(user: &User) -> String {
    match auth::is_token(user) {
        true => user.id.clone(),
        false => user.username.trim().to_lowercase(),
    }
}

fn read(permissions: &str) -> BTreeSet<Permission> {
    permissions.split(',').filter_map(Permission::named).collect()
}

fn saved(permissions: &BTreeSet<Permission>) -> String {
    permissions.iter().map(|p| p.name()).collect::<Vec<_>>().join(",")
}

pub async fn all(store: &Store) -> Result<Vec<Role>> {
    let custom: Vec<(String, String, String)> =
        sqlx::query_as("SELECT name, permissions, note FROM roles ORDER BY name")
            .fetch_all(&store.pool())
            .await?;
    let built_in = BUILT_IN.iter().map(|(name, note, permissions)| Role {
        name: (*name).to_owned(),
        permissions: permissions.iter().copied().collect(),
        note: (*note).to_owned(),
        built_in: true,
    });
    let custom = custom.into_iter().map(|(name, permissions, note)| Role {
        name,
        permissions: read(&permissions),
        note,
        built_in: false,
    });
    Ok(built_in.chain(custom).collect())
}

pub async fn save(store: &Store, name: &str, permissions: &[String], note: &str) -> Result<()> {
    let built_in = BUILT_IN.iter().any(|(built_in, ..)| *built_in == name);
    if !crate::services::valid_name(name) || built_in || RESERVED.contains(&name) {
        return Err(invalid("invalid_role"));
    }
    let mut wanted = permissions
        .iter()
        .map(|p| Permission::named(p).ok_or(invalid("invalid_permission")))
        .collect::<Result<BTreeSet<_>>>()?;
    if wanted.is_empty() || note.chars().count() > 200 {
        return Err(invalid("invalid_role"));
    }
    wanted.insert(See);
    let known = all(store).await?;
    if known.len() >= MAX_ROLES && !known.iter().any(|role| role.name == name) {
        return Err(AppError::Api(StatusCode::CONFLICT, "too_many_roles"));
    }
    sqlx::query(
        "INSERT INTO roles (name, permissions, note) VALUES ($1, $2, $3)
         ON CONFLICT (name) DO UPDATE SET permissions = excluded.permissions, note = excluded.note",
    )
    .bind(name)
    .bind(saved(&wanted))
    .bind(note.trim())
    .execute(&store.pool())
    .await?;
    store.touched("roles", "name", name);
    Ok(())
}

pub async fn delete(store: &Store, name: &str) -> Result<()> {
    let used: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM grants WHERE role = $1")
        .bind(name)
        .fetch_one(&store.pool())
        .await?;
    if used > 0 {
        return Err(AppError::Api(StatusCode::CONFLICT, "role_in_use"));
    }
    let done = sqlx::query("DELETE FROM roles WHERE name = $1")
        .bind(name)
        .execute(&store.pool())
        .await?;
    store.touched("roles", "name", name);
    match done.rows_affected() {
        0 => Err(AppError::Api(StatusCode::NOT_FOUND, "not_found")),
        _ => Ok(()),
    }
}

pub async fn grants(store: &Store) -> Result<BTreeMap<String, Vec<Grant>>> {
    let rows: Vec<(String, String, Option<String>)> =
        sqlx::query_as("SELECT subject, role, project FROM grants ORDER BY project, role")
            .fetch_all(&store.pool())
            .await?;
    let mut found: BTreeMap<String, Vec<Grant>> = BTreeMap::new();
    for (subject, role, project) in rows {
        found.entry(subject).or_default().push(Grant { role, project });
    }
    Ok(found)
}

async fn grants_of(store: &Store, subject: &str) -> Result<Vec<Grant>> {
    Ok(sqlx::query_as("SELECT role, project FROM grants WHERE subject = $1")
        .bind(subject)
        .fetch_all(&store.pool())
        .await?)
}

pub async fn set_grants(store: &Store, subject: &str, grants: &[Grant]) -> Result<()> {
    let grants: BTreeSet<&Grant> = grants.iter().collect();
    let mut tx = store.pool().begin().await?;
    sqlx::query("DELETE FROM grants WHERE subject = $1")
        .bind(subject)
        .execute(&mut *tx)
        .await?;
    for grant in grants {
        sqlx::query("INSERT INTO grants (id, subject, role, project) VALUES ($1, $2, $3, $4)")
            .bind(Uuid::new_v4().to_string())
            .bind(subject)
            .bind(&grant.role)
            .bind(&grant.project)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    store.touched("grants", "subject", subject);
    Ok(())
}

fn total(roles: &[Role], grants: &[Grant]) -> Reach {
    let mut reach = Reach::default();
    for grant in grants {
        if let Some(role) = roles.iter().find(|role| role.name == grant.role) {
            reach.add(role.permissions.iter().copied(), grant.project.as_deref());
        }
    }
    reach
}

/// What `grants` add up to, once it's clear that they make sense.
pub async fn check(store: &Store, grants: &[Grant]) -> Result<Reach> {
    if grants.len() > MAX_GRANTS {
        return Err(invalid("too_many_roles"));
    }
    let roles = all(store).await?;
    for grant in grants {
        if !roles.iter().any(|role| role.name == grant.role) {
            return Err(invalid("invalid_role"));
        }
        if grant
            .project
            .as_deref()
            .is_some_and(|project| !crate::services::valid_name(project))
        {
            return Err(invalid("invalid_project"));
        }
    }
    Ok(total(&roles, grants))
}

/// The roles a person has, on their own and through their organization.
pub async fn held(store: &Store, user: &User) -> Result<Vec<Grant>> {
    let mut grants = grants_of(store, &subject(user)).await?;
    for role in orgs::held(store, user).await? {
        grants.extend(grants_of(store, &orgs::subject(&role)).await?);
    }
    Ok(grants)
}

pub async fn reach(store: &Store, user: &User) -> Result<Reach> {
    if user.role == ADMIN {
        return Ok(Reach::full());
    }
    if let Some(id) = auth::token_of(user) {
        return match store.dev_token(id).await? {
            Some(token) => token_reach(store, &token).await,
            None => Ok(Reach::default()),
        };
    }
    let grants = held(store, user).await?;
    if grants.is_empty() {
        return Ok(Reach::default());
    }
    Ok(total(&all(store).await?, &grants))
}

/// What the grants of `subject` add up to on their own.
pub async fn reach_of(store: &Store, subject: &str) -> Result<Reach> {
    Ok(total(&all(store).await?, &grants_of(store, subject).await?))
}

pub async fn token_reach(store: &Store, token: &DevToken) -> Result<Reach> {
    let mut reach = match token.project.as_deref() {
        None => Reach::of(CLUSTER_TOKEN, None),
        Some(BY_ROLES) => {
            let grants = grants_of(store, &auth::token_id(&token.id)).await?;
            total(&all(store).await?, &grants)
        }
        Some(project) => Reach::of(PROJECT_TOKEN, Some(project)),
    };
    reach.everywhere.remove(&People);
    Ok(reach)
}

pub async fn token_caller(store: &Store, token: DevToken) -> Result<Caller> {
    Ok(Caller {
        reach: token_reach(store, &token).await?,
        by: match token.project.as_deref() {
            None => "a developer token".into(),
            Some(BY_ROLES) => format!("the {} token", token.name),
            Some(project) => format!("the {project} project token"),
        },
        user: User {
            id: auth::token_id(&token.id),
            username: token.name,
            role: LIMITED.into(),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn store() -> (Store, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("innos-roles-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        (crate::store::open(&dir.join("innos.db")).await.unwrap(), dir)
    }

    fn person(name: &str) -> User {
        User {
            id: "1".into(),
            username: name.into(),
            role: LIMITED.into(),
        }
    }

    fn grant(role: &str, project: Option<&str>) -> Grant {
        Grant {
            role: role.into(),
            project: project.map(str::to_owned),
        }
    }

    #[test]
    fn only_admins_manage_people_out_of_the_box() {
        for (name, _, permissions) in BUILT_IN {
            assert!(permissions.contains(&See), "{name}");
            assert!(!permissions.contains(&People), "{name}");
            assert!(!permissions.contains(&Permission::Audit), "{name}");
        }
    }

    #[tokio::test]
    async fn grants_add_up() {
        let (store, dir) = store().await;
        let sam = person("Sam@Example.com");
        assert_eq!(reach(&store, &sam).await.unwrap(), Reach::default());
        set_grants(
            &store,
            "sam@example.com",
            &[grant("viewer", None), grant("developer", Some("shop"))],
        )
        .await
        .unwrap();
        let has = reach(&store, &sam).await.unwrap();
        assert!(has.may(Logs));
        assert!(!has.may(Deploy));
        assert!(has.may_in(Deploy, Some("shop")));
        assert!(!has.may_in(Deploy, Some("blog")));
        set_grants(&store, "sam@example.com", &[]).await.unwrap();
        assert_eq!(reach(&store, &sam).await.unwrap(), Reach::default());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn custom_roles_are_checked() {
        let (store, dir) = store().await;
        for name in ["viewer", "admin", "limited", "On Call"] {
            assert!(save(&store, name, &["see".into()], "").await.is_err(), "{name}");
        }
        assert!(save(&store, "on-call", &["root".into()], "").await.is_err());
        save(&store, "on-call", &["operate".into()], "Restarts things.").await.unwrap();
        let reach = check(&store, &[grant("on-call", None)]).await.unwrap();
        assert_eq!(reach, Reach::of([See, Operate], None));
        assert!(check(&store, &[grant("nothing", None)]).await.is_err());

        set_grants(&store, "sam", &[grant("on-call", None)]).await.unwrap();
        assert!(delete(&store, "on-call").await.is_err());
        set_grants(&store, "sam", &[]).await.unwrap();
        delete(&store, "on-call").await.unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn tokens_keep_what_they_had_and_never_manage_people() {
        let (store, dir) = store().await;
        let old = store.add_dev_token("Laptop", b"1", None).await.unwrap();
        assert!(token_reach(&store, &old).await.unwrap().may(Deploy));
        let shop = store.add_dev_token("Shop", b"2", Some("shop")).await.unwrap();
        let shop = token_reach(&store, &shop).await.unwrap();
        assert!(shop.may_in(Deploy, Some("shop")) && !shop.may(See));

        save(&store, "hr", &["people".into()], "").await.unwrap();
        let token = store.add_dev_token("Script", b"3", Some(BY_ROLES)).await.unwrap();
        assert_eq!(token_reach(&store, &token).await.unwrap(), Reach::default());
        let id = auth::token_id(&token.id);
        set_grants(&store, &id, &[grant("hr", None)]).await.unwrap();
        let caller = token_caller(&store, token).await.unwrap();
        assert_eq!(caller.reach, Reach::of([See], None));
        assert_eq!(reach(&store, &caller.user).await.unwrap(), caller.reach);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
