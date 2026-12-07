use std::{fs, io, os::unix::fs::PermissionsExt, path::Path, sync::Arc};

use axum::{
    Json, Router,
    extract::{ConnectInfo, Path as UrlPath, Query, State, connect_info::Connected},
    http::StatusCode,
    routing::get,
    serve::IncomingStream,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::UnixListener;

use super::{Item, Listed, Status, Which};
use crate::{
    api::Server,
    auth::ADMIN,
    error::{AppError, Result},
    store::User,
};

pub const DEFAULT_PATH: &str = "/run/innos/control.sock";

#[derive(Clone, Copy, Debug)]
pub struct Peer {
    uid: Option<u32>,
}

impl Connected<IncomingStream<'_, UnixListener>> for Peer {
    fn connect_info(stream: IncomingStream<'_, UnixListener>) -> Self {
        Self {
            uid: stream.io().peer_cred().ok().map(|cred| cred.uid()),
        }
    }
}

#[derive(Clone)]
struct Shared {
    server: Arc<Server>,
    desktop_user: Option<String>,
}

impl std::ops::Deref for Shared {
    type Target = Server;

    fn deref(&self) -> &Server {
        &self.server
    }
}

fn router(server: Shared) -> Router {
    Router::new()
        .route("/status", get(status))
        .route("/items", get(list).post(create))
        .route("/items/{id}", get(read).put(change).delete(remove))
        .with_state(server)
}

pub fn listen(server: Arc<Server>, path: &Path, desktop_user: Option<String>) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o666))?;
    let shared = Shared {
        server,
        desktop_user,
    };
    let app = router(shared).into_make_service_with_connect_info::<Peer>();
    tokio::spawn(async move {
        if let Err(error) = axum::serve(listener, app).await {
            tracing::warn!(%error, "the local vault socket stopped");
        }
    });
    Ok(())
}

#[derive(Deserialize)]
struct Choice {
    #[serde(default = "mine")]
    vault: Which,
}

fn mine() -> Which {
    Which::Mine
}

async fn caller(server: &Shared, peer: Peer, which: Which) -> Result<User> {
    let uid = peer
        .uid
        .ok_or(AppError::Api(StatusCode::UNAUTHORIZED, "unauthenticated"))?;
    let no_person = || AppError::Api(StatusCode::FORBIDDEN, "no_person");
    match (uid, which) {
        (0, Which::Server) => Ok(User {
            id: "root".into(),
            username: "root".into(),
            role: ADMIN.into(),
        }),
        (0, Which::Mine) => Err(no_person()),
        (_, Which::Server) => Err(AppError::Api(StatusCode::FORBIDDEN, "forbidden")),
        (uid, Which::Mine) => {
            let account = server
                .auth
                .accounts()
                .list()
                .into_iter()
                .find(|account| account.uid == uid)
                .ok_or_else(no_person)?;
            if server.desktop_user.as_deref() == Some(account.name.as_str()) {
                return server.auth.owner().await?.ok_or_else(no_person);
            }
            server
                .auth
                .person_for_linux(&account.name)
                .await?
                .ok_or_else(no_person)
        }
    }
}

async fn status(
    State(server): State<Shared>,
    ConnectInfo(peer): ConnectInfo<Peer>,
) -> Result<Json<Status>> {
    let which = if peer.uid == Some(0) {
        Which::Server
    } else {
        Which::Mine
    };
    let user = caller(&server, peer, which).await?;
    Ok(Json(server.vaults.status(&user).await?))
}

async fn list(
    State(server): State<Shared>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    Query(choice): Query<Choice>,
) -> Result<Json<Vec<Listed>>> {
    let user = caller(&server, peer, choice.vault).await?;
    Ok(Json(server.vaults.list(choice.vault, &user).await?))
}

async fn read(
    State(server): State<Shared>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    Query(choice): Query<Choice>,
    UrlPath(id): UrlPath<String>,
) -> Result<Json<Item>> {
    let user = caller(&server, peer, choice.vault).await?;
    Ok(Json(server.vaults.get(choice.vault, &user, &id).await?))
}

async fn create(
    State(server): State<Shared>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    Query(choice): Query<Choice>,
    Json(item): Json<Item>,
) -> Result<(StatusCode, Json<Value>)> {
    let user = caller(&server, peer, choice.vault).await?;
    let id = server.vaults.save(choice.vault, &user, None, item).await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}

async fn change(
    State(server): State<Shared>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    Query(choice): Query<Choice>,
    UrlPath(id): UrlPath<String>,
    Json(item): Json<Item>,
) -> Result<StatusCode> {
    let user = caller(&server, peer, choice.vault).await?;
    server
        .vaults
        .save(choice.vault, &user, Some(&id), item)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove(
    State(server): State<Shared>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    Query(choice): Query<Choice>,
    UrlPath(id): UrlPath<String>,
) -> Result<StatusCode> {
    let user = caller(&server, peer, choice.vault).await?;
    if !server.vaults.delete(choice.vault, &user, &id).await? {
        return Err(AppError::Api(StatusCode::NOT_FOUND, "not_found"));
    }
    Ok(StatusCode::NO_CONTENT)
}
