use std::{collections::BTreeMap, net::SocketAddr, time::Duration};

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, put},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Admin, AppState, May, forbidden, may_change, needs};
use crate::{
    audit::{self, Entry, Search},
    copies::robot,
    deploy::reading::{ORG_ROLES, ROLES},
    orgs,
    roles::{self, Grant},
};
use innos::{
    auth::ADMIN,
    error::{AppError, Result},
    roles::Permission,
};

const ASK_WAIT: Duration = Duration::from_secs(4);

pub(super) fn routes(api: Router<AppState>) -> Router<AppState> {
    api.route("/roles", get(list))
        .route("/roles/{name}", put(save).delete(remove))
        .route("/roles/organization/{id}", put(give_organization))
        .route("/people/{id}/roles", put(give))
        .route("/audit", get(log))
        .route("/audit/local", get(local))
}

async fn list(State(state): State<AppState>, _: May<needs::People>) -> Result<Json<Value>> {
    let store = state.auth.store();
    let mut given: BTreeMap<String, Vec<Grant>> = roles::grants(store).await?;
    given.retain(|subject, _| !subject.starts_with("token:") && !orgs::is_subject(subject));
    state.remote.check_soon();
    let permissions: Vec<Value> = Permission::ALL
        .iter()
        .map(|p| json!({ "name": p, "per_project": p.per_project() }))
        .collect();
    Ok(Json(json!({
        "roles": roles::all(store).await?,
        "permissions": permissions,
        "people": given,
        "organization": orgs::known(store).await?,
    })))
}

#[derive(Deserialize)]
struct SaveRole {
    permissions: Vec<String>,
    #[serde(default)]
    note: String,
}

async fn save(
    State(state): State<AppState>,
    _: Admin,
    Path(name): Path<String>,
    Json(body): Json<SaveRole>,
) -> Result<StatusCode> {
    state.role.takes_roles().await?;
    roles::save(state.auth.store(), &name, &body.permissions, &body.note).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove(
    State(state): State<AppState>,
    _: Admin,
    Path(name): Path<String>,
) -> Result<StatusCode> {
    roles::delete(state.auth.store(), &name).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Give {
    roles: Vec<Grant>,
}

async fn give(
    State(state): State<AppState>,
    May(who, _): May<needs::People>,
    Path(id): Path<String>,
    Json(body): Json<Give>,
) -> Result<StatusCode> {
    state.role.takes_roles().await?;
    let person = may_change(&state, &who, &id).await?;
    if person.role == ADMIN {
        return Err(AppError::Api(StatusCode::CONFLICT, "admin_has_everything"));
    }
    let subject = roles::subject(&person);
    if !who.is_admin() && subject == roles::subject(&who.user) {
        return Err(AppError::Api(StatusCode::CONFLICT, "yourself"));
    }
    let store = state.auth.store();
    let wanted = roles::check(store, &body.roles).await?;
    if !who.reach.covers(&wanted) {
        return Err(forbidden());
    }
    roles::set_grants(store, &subject, &body.roles).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Gives roles to everyone who has a role in the server's innaticalCloud organization.
async fn give_organization(
    State(state): State<AppState>,
    May(who, _): May<needs::People>,
    Path(id): Path<String>,
    Json(body): Json<Give>,
) -> Result<StatusCode> {
    let behind = state.cluster.lacking(&[ROLES, ORG_ROLES].into()).await;
    if !behind.is_empty() {
        return Err(crate::failed::behind_on(
            "Not every server knows about organization roles yet.",
            &behind,
        ));
    }
    let store = state.auth.store();
    if orgs::role_name(store, &id).await?.is_none() {
        return Err(AppError::Api(StatusCode::NOT_FOUND, "not_found"));
    }
    let subject = orgs::subject(&id);
    let wanted = roles::check(store, &body.roles).await?;
    let have = roles::reach_of(store, &subject).await?;
    if !who.reach.covers(&wanted) || !who.reach.covers(&have) {
        return Err(forbidden());
    }
    roles::set_grants(store, &subject, &body.roles).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
struct Seen {
    #[serde(flatten)]
    entry: Entry,
    server: String,
}

#[derive(Serialize)]
struct Log {
    entries: Vec<Seen>,
    unreachable: Vec<String>,
}

async fn log(
    State(state): State<AppState>,
    _: May<needs::Audit>,
    Query(search): Query<Search>,
) -> Result<Json<Log>> {
    let servers = match state.cluster.view().await? {
        Some(view) => view.servers,
        None => {
            let entries = audit::list(state.auth.store(), &search).await?;
            return Ok(Json(Log {
                entries: entries
                    .into_iter()
                    .map(|entry| Seen {
                        entry,
                        server: String::new(),
                    })
                    .collect(),
                unreachable: Vec::new(),
            }));
        }
    };
    let asked = servers.iter().map(|server| {
        let (state, search) = (state.clone(), search.clone());
        async move {
            let found = match server.me {
                true => audit::list(state.auth.store(), &search).await,
                false => ask(&state, &server.id, &search).await,
            };
            (server.name.clone(), found)
        }
    });
    let mut log = Log {
        entries: Vec::new(),
        unreachable: Vec::new(),
    };
    for (server, found) in futures_util::future::join_all(asked).await {
        match found {
            Ok(entries) => log.entries.extend(entries.into_iter().map(|entry| Seen {
                entry,
                server: server.clone(),
            })),
            Err(_) => log.unreachable.push(server),
        }
    }
    log.entries.sort_by_key(|seen| std::cmp::Reverse(seen.entry.at));
    log.entries.truncate(search.limit() as usize);
    Ok(Json(log))
}

async fn ask(state: &AppState, server: &str, search: &Search) -> Result<Vec<Entry>> {
    let id = server.parse().map_err(AppError::internal)?;
    let mut query = format!("limit={}", search.limit());
    if let Some(until) = search.until {
        query += &format!("&until={until}");
    }
    if let Some(who) = &search.who {
        query += &format!("&who={}", super::server::encoded(who));
    }
    let asked = async {
        let response = super::relayed(
            state,
            id,
            &robot(),
            SocketAddr::from(([127, 0, 0, 1], 0)),
            "GET",
            format!("/api/audit/local?{query}"),
            None,
        )
        .await?;
        serde_json::from_value(super::relayed_json(response).await?).map_err(AppError::internal)
    };
    tokio::time::timeout(ASK_WAIT, asked)
        .await
        .map_err(|_| AppError::Api(StatusCode::BAD_GATEWAY, "server_unreachable"))?
}

async fn local(
    State(state): State<AppState>,
    _: May<needs::Audit>,
    Query(search): Query<Search>,
) -> Result<Json<Vec<Entry>>> {
    Ok(Json(audit::list(state.auth.store(), &search).await?))
}
