use std::time::Duration;

use axum::http::{Request, StatusCode, header};
use http_body_util::{BodyExt, Limited};
use openraft::async_runtime::WatchReceiver;
use serde::{Serialize, de::DeserializeOwned};
use tokio::time::timeout;

use super::{Cluster, identity};
use crate::logbook::{Append, Line, Read};
use innos::error::{AppError, Result};

const WAIT: Duration = Duration::from_secs(10);
const MAX_REPLY: usize = 32 << 20;

#[derive(serde::Deserialize)]
pub(super) struct Have {
    source: String,
}

#[derive(Clone, Debug)]
pub struct LogMember {
    pub id: u64,
    pub name: String,
    pub down: bool,
    pub witness: bool,
}

impl Cluster {
    pub async fn log_members(&self) -> Option<(u64, Vec<LogMember>)> {
        let running = self.running.read().await.clone()?;
        let me = running.identity.node;
        let witnesses = running.shared.borrow().witnesses.clone();
        let membership = running.raft.metrics().borrow_watched().membership_config.clone();
        let members = membership
            .membership()
            .nodes()
            .map(|(id, member)| LogMember {
                id: *id,
                name: member.name.clone(),
                down: *id != me && self.down(*id),
                witness: witnesses.contains(id),
            })
            .collect();
        Some((me, members))
    }

    pub async fn log_call<B: Serialize, T: DeserializeOwned>(&self, node: u64, path: &str, body: &B) -> Result<T> {
        let unreachable = || AppError::Api(StatusCode::BAD_GATEWAY, "server_unreachable");
        let running = self.current().await?;
        let address = running
            .raft
            .metrics()
            .borrow_watched()
            .membership_config
            .membership()
            .get_node(&node)
            .map(|member| member.address.clone())
            .ok_or(AppError::Api(StatusCode::NOT_FOUND, "server_not_found"))?;
        let name = identity::node_name(node);
        let body = serde_json::to_vec(body).map_err(AppError::internal)?;
        let request = Request::post(path)
            .header(header::HOST, &name)
            .header(header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(body))
            .map_err(AppError::internal)?;
        let call = async {
            let response = self
                .pool
                .send(&address, &name, running.tls.clone(), request)
                .await
                .map_err(|_| unreachable())?;
            let status = response.status();
            let bytes = Limited::new(response.into_body(), MAX_REPLY)
                .collect()
                .await
                .map_err(|_| unreachable())?
                .to_bytes();
            if !status.is_success() {
                return Err(AppError::Internal(format!("{path} on {node}: {status}")));
            }
            serde_json::from_slice(&bytes).map_err(AppError::internal)
        };
        timeout(WAIT, call).await.map_err(|_| unreachable())?
    }

    fn logbook(&self) -> Result<&crate::logbook::Logbook> {
        self.services
            .get()
            .map(|services| services.logbook.as_ref())
            .ok_or(AppError::Api(StatusCode::SERVICE_UNAVAILABLE, "not_running"))
    }

    pub(super) async fn log_append(&self, sent: Append) -> Result<u64> {
        self.logbook()?.receive(sent).await
    }

    pub(super) async fn log_have(&self, asked: Have) -> Result<std::collections::BTreeMap<String, u64>> {
        Ok(self.logbook()?.have(&asked.source).await)
    }

    pub(super) async fn log_read(&self, asked: Read) -> Result<Vec<Line>> {
        if !crate::services::valid_name(&asked.service) {
            return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_name"));
        }
        Ok(self
            .logbook()?
            .read(&asked.service, asked.since.as_deref(), asked.tail)
            .await)
    }
}
