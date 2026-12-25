use crate::store::{FilePassword, Schedule, Screen, ServiceAccess};
use std::{collections::BTreeMap, future::Future, net::SocketAddr, sync::Arc};

use axum::{
    Json, Router,
    body::Body,
    extract::{ConnectInfo, Path, Query, RawQuery, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
pub use innos::api::*;
use innos::{
    accounts::{self},
    auth::{self},
    error::{AppError, Result},
    files::{self},
    roles::{Caller, Permission, needs},
    store::{Mode, User},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    dav,
    docker::Container,
    jobs::Job,
    node::Node,
    remote::{Remote, View},
    services::{Backup, BackupKind, FromStore, Opens, Others, Service},
    template,
};

mod alerts;
mod backups;
mod innatical_id;
mod metrics;
mod jobs;
mod packages;
mod roles;
pub(crate) mod scope;
mod server;
mod v1;

pub use server::{invite_person, relayed, relayed_json};

pub type AppState = Node;

pub fn setup_router(node: Node, ui: Arc<crate::server_ui::ServerUi>) -> Router {
    status_router(
        node.core.clone(),
        server::setup_routes(Router::new()).with_state(node),
        crate::server_ui::routes(ui),
    )
}

pub fn extra(node: Node, ui: Arc<crate::server_ui::ServerUi>) -> Extra {
    Extra {
        api: innatical_id::api(metrics::routes(alerts::routes(backups::routes(
            packages::routes(jobs::routes(roles::routes(server::routes(v1::routes(Router::new()))))),
        ))))
        .with_state(node.clone()),
        root: innatical_id::root(metrics::scrape_routes(server::dav(Router::new())))
            .with_state(node)
            .merge(crate::server_ui::routes(ui)),
    }
}
