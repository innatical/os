use std::{collections::BTreeMap, path::Path, sync::Arc};

use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};

use super::{Found, FoundItem, Index, Pick};
use crate::{
    api::{AppState, Person, Server, linux_account, native_caller},
    error::Result,
    files::Files,
    store::User,
};

const SHOWN: usize = 12;
const FROM_EACH_APP: usize = 5;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/search", get(search))
        .route("/search/open", post(open))
        .route("/search/picks", post(pick).delete(forget_picks))
        .route("/search/settings", get(settings).put(set_settings))
}

async fn theirs(state: &Server, person: &User) -> Result<(Arc<Index>, Option<Files>)> {
    let index = state.search.of(&person.id).await?;
    let account = linux_account(state, person).await?.filter(|account| account.home != Path::new("/"));
    Ok((index, account.map(|account| Files::looking(account.home, account.uid, account.gid))))
}

/// Has apps catch up on what they've added, in the background.
fn ask_apps(state: AppState, person: User, index: &Arc<Index>) {
    let Some(asking) = index.ask_apps() else { return };
    let index = index.clone();
    tokio::spawn(async move {
        let _asking = asking;
        for app in state.native.searchable() {
            if !index.app_on(&app.id).await.unwrap_or(false) {
                continue;
            }
            let caller = native_caller(&state, person.clone(), None).await;
            if let Err(error) = state.native.update_search(&app.id, caller).await {
                tracing::warn!(app = app.id, %error, "updating what an app adds to search");
            }
        }
    });
}

#[derive(Serialize)]
struct Opened {
    picks: Vec<Pick>,
}

async fn open(State(state): State<AppState>, Person(person): Person) -> Result<Json<Opened>> {
    let (index, files) = theirs(&state, &person).await?;
    if let Some(files) = files
        && index.files_on().await?
    {
        index.freshen(files);
    }
    ask_apps(state, person, &index);
    Ok(Json(Opened { picks: index.picks().await? }))
}

#[derive(Deserialize)]
struct Asked {
    q: String,
}

#[derive(Serialize)]
struct Answer {
    /// Whether every file has been looked at and apps have caught up. Until then, asking again may find more.
    ready: bool,
    files: Vec<Found>,
    items: Vec<FoundItem>,
}

async fn search(
    State(state): State<AppState>,
    Person(person): Person,
    Query(asked): Query<Asked>,
) -> Result<Json<Answer>> {
    let (index, files) = theirs(&state, &person).await?;
    let mut ready = !index.asking();
    let mut items = Vec::new();
    for app in state.native.searchable() {
        items.extend(index.find_items(&app.id, &asked.q, FROM_EACH_APP).await?);
    }
    let Some(files) = files else {
        return Ok(Json(Answer { ready, files: Vec::new(), items }));
    };
    ready &= !index.files_on().await? || index.ready().await?;
    let mut files = index.find(&files, &asked.q, SHOWN).await?;
    files.retain(|file| !items.iter().any(|item| item.file.as_ref() == Some(&file.path)));
    Ok(Json(Answer { ready, files, items }))
}

async fn pick(State(state): State<AppState>, Person(person): Person, Json(body): Json<Pick>) -> Result<StatusCode> {
    state.search.of(&person.id).await?.pick(body).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn forget_picks(State(state): State<AppState>, Person(person): Person) -> Result<StatusCode> {
    state.search.of(&person.id).await?.forget_picks().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
struct AppSetting {
    id: String,
    name: String,
    on: bool,
}

#[derive(Serialize)]
struct Settings {
    files: bool,
    /// The apps that add to search.
    apps: Vec<AppSetting>,
}

async fn settings(State(state): State<AppState>, Person(person): Person) -> Result<Json<Settings>> {
    let index = state.search.of(&person.id).await?;
    let mut apps = Vec::new();
    for app in state.native.searchable() {
        let on = index.app_on(&app.id).await?;
        apps.push(AppSetting { id: app.id, name: app.name, on });
    }
    Ok(Json(Settings { files: index.files_on().await?, apps }))
}

#[derive(Deserialize)]
struct Change {
    files: Option<bool>,
    #[serde(default)]
    apps: BTreeMap<String, bool>,
}

async fn set_settings(
    State(state): State<AppState>,
    Person(person): Person,
    Json(body): Json<Change>,
) -> Result<StatusCode> {
    let (index, files) = theirs(&state, &person).await?;
    if let Some(on) = body.files {
        index.set_files(on).await?;
        if let Some(files) = files.filter(|_| on) {
            index.freshen(files);
        }
    }
    let known = state.native.searchable();
    for app in known.iter().filter(|app| body.apps.contains_key(&app.id)) {
        index.set_app(&app.id, body.apps[&app.id]).await?;
    }
    if body.apps.values().any(|on| *on) {
        ask_apps(state, person, &index);
    }
    Ok(StatusCode::NO_CONTENT)
}
