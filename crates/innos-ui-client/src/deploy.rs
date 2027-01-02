use serde_json::{Value, json};

use crate::{
    Api, Backup, CloudDisk, Connection, ContainerStats, DatabaseAnswer, DatabaseReading, DatabaseTable,
    DeployKey, DeployedJobs, Deployment, EntryStatus, LogLine, PlanReply, Result, RewindWindow, ServiceLoad, Tried,
    ops::encode,
};

impl Api {
    pub async fn deployment(&self) -> Result<Deployment> {
        self.get("/deploy").await
    }

    pub async fn plan_deploy(&self, source: &str) -> Result<PlanReply> {
        self.post("/deploy/plan", json!({ "source": source })).await
    }

    pub async fn apply_deploy(&self, source: &str, name: &str) -> Result<Deployment> {
        self.put("/deploy", json!({ "source": source, "name": name }))
            .await
    }

    pub async fn connect_git(
        &self,
        url: &str,
        branch: &str,
        path: &str,
        access: &str,
        token: Option<&str>,
    ) -> Result<Deployment> {
        let mut body = json!({ "url": url, "branch": branch, "path": path, "access": access });
        if let Some(token) = token {
            body["token"] = json!(token);
        }
        self.put("/deploy/git", body).await
    }

    pub async fn disconnect_git(&self) -> Result<Value> {
        self.delete("/deploy/git").await
    }

    pub async fn deploy_key(&self) -> Result<DeployKey> {
        self.post("/deploy/key", json!({})).await
    }

    pub async fn pull_deploy(&self) -> Result<Deployment> {
        self.post("/deploy/pull", json!({})).await
    }

    pub async fn disks(&self) -> Result<Vec<CloudDisk>> {
        self.get("/deploy/disks").await
    }

    pub async fn delete_disk(&self, name: &str) -> Result<Value> {
        self.delete(&format!("/deploy/disks/{}", encode(name))).await
    }

    pub async fn try_disk_provider(&self, name: &str, server: &str) -> Result<Tried> {
        let path = format!("/deploy/disks/providers/{}/try", encode(name));
        self.post(&path, json!({ "server": server })).await
    }

    pub async fn stop_deploy(&self) -> Result<Value> {
        self.delete("/deploy").await
    }

    pub async fn rollback_deploy(&self, id: i64) -> Result<Deployment> {
        self.post("/deploy/rollback", json!({ "id": id })).await
    }

    pub async fn approve_deploy(&self) -> Result<Deployment> {
        self.post("/deploy/approve", json!({})).await
    }

    pub async fn skip_deploy(&self) -> Result<Deployment> {
        self.post("/deploy/skip", json!({})).await
    }

    pub async fn resume_deploy(&self) -> Result<Deployment> {
        self.post("/deploy/resume", json!({})).await
    }

    pub async fn deploy_settings(&self, approve: bool) -> Result<Deployment> {
        self.put("/deploy/settings", json!({ "approve": approve }))
            .await
    }

    pub async fn set_service_secret(
        &self,
        service: &str,
        name: &str,
        value: &str,
    ) -> Result<Deployment> {
        self.put(
            &format!("/deploy/services/{}/secrets/{}", encode(service), encode(name)),
            json!({ "value": value }),
        )
        .await
    }

    pub async fn delete_service_secret(&self, service: &str, name: &str) -> Result<Deployment> {
        self.delete(&format!(
            "/deploy/services/{}/secrets/{}",
            encode(service),
            encode(name)
        ))
        .await
    }

    pub async fn set_project_secret(
        &self,
        project: &str,
        name: &str,
        value: &str,
    ) -> Result<Deployment> {
        self.put(
            &format!("/deploy/projects/{}/secrets/{}", encode(project), encode(name)),
            json!({ "value": value }),
        )
        .await
    }

    pub async fn delete_project_secret(&self, project: &str, name: &str) -> Result<Deployment> {
        self.delete(&format!(
            "/deploy/projects/{}/secrets/{}",
            encode(project),
            encode(name)
        ))
        .await
    }

    pub async fn forget_service_vault(&self, service: &str) -> Result<Deployment> {
        self.delete(&format!("/deploy/services/{}/vault", encode(service)))
            .await
    }

    pub async fn set_entry(
        &self,
        server: &str,
        entry: bool,
        ports: bool,
        only: bool,
    ) -> Result<Deployment> {
        self.put(
            &format!("/cluster/servers/{server}/entry"),
            json!({ "entry": entry, "ports": ports, "only": only }),
        )
        .await
    }

    pub async fn set_tunnel(&self, token: &str) -> Result<Deployment> {
        self.put("/deploy/tunnel", json!({ "token": token })).await
    }

    pub async fn remove_tunnel(&self) -> Result<Deployment> {
        self.delete("/deploy/tunnel").await
    }

    pub async fn retry_certificates(&self) -> Result<Value> {
        self.post("/deploy/certificates/retry", json!({})).await
    }

    pub async fn entry_status(&self, server: &str) -> Result<EntryStatus> {
        self.get(&self.on(Some(server), "/entry/status")).await
    }

    pub async fn move_now(&self, service: &str) -> Result<Deployment> {
        self.post("/deploy/move-now", json!({ "service": service })).await
    }

    pub async fn steer_rollout(&self, service: &str, action: &str) -> Result<Deployment> {
        self.post("/deploy/rollout", json!({ "service": service, "action": action })).await
    }

    pub async fn service_stats(&self, name: &str, server: &str) -> Result<Vec<ContainerStats>> {
        self.get(&self.on(Some(server), &format!("/services/{}/stats", encode(name))))
            .await
    }

    pub async fn service_load(&self, name: &str, server: &str) -> Result<ServiceLoad> {
        self.get(&self.on(Some(server), &format!("/services/{}/load", encode(name))))
            .await
    }

    pub async fn deployed_jobs(&self) -> Result<DeployedJobs> {
        self.get("/deploy/jobs").await
    }

    pub async fn run_job(&self, name: &str) -> Result<Value> {
        self.post(&format!("/deploy/jobs/{}/run", encode(name)), json!({})).await
    }

    pub async fn restart_on(&self, name: &str, server: &str) -> Result<Value> {
        self.post(
            &self.on(Some(server), &format!("/services/{}/restart", encode(name))),
            json!({}),
        )
        .await
    }

    pub async fn service_logs(
        &self,
        name: &str,
        server: &str,
        tail: u32,
        since: Option<&str>,
    ) -> Result<Vec<LogLine>> {
        let since = since.map(|s| format!("&since={}", encode(s))).unwrap_or_default();
        self.get(&self.on(
            Some(server),
            &format!("/services/{}/logs?tail={tail}{since}", encode(name)),
        ))
        .await
    }

    pub async fn service_history(&self, name: &str, tail: u32, since: Option<&str>) -> Result<Vec<LogLine>> {
        let since = since.map(|s| format!("&since={}", encode(s))).unwrap_or_default();
        self.get(&format!("/deploy/services/{}/logs?tail={tail}{since}", encode(name)))
            .await
    }

    pub async fn database_reading(&self, name: &str, server: &str) -> Result<DatabaseReading> {
        self.get(&self.on(Some(server), &format!("/services/{}/database", encode(name))))
            .await
    }

    pub async fn database_query(
        &self,
        name: &str,
        server: &str,
        inside: &str,
        query: &str,
        write: bool,
    ) -> Result<DatabaseAnswer> {
        self.post(
            &self.on(
                Some(server),
                &format!("/services/{}/database/query", encode(name)),
            ),
            json!({ "inside": inside, "query": query, "write": write }),
        )
        .await
    }

    pub async fn database_tables(
        &self,
        name: &str,
        server: &str,
        inside: &str,
    ) -> Result<Vec<DatabaseTable>> {
        self.get(&self.on(
            Some(server),
            &format!(
                "/services/{}/database/tables?inside={}",
                encode(name),
                encode(inside)
            ),
        ))
        .await
    }

    pub async fn rewind_window(&self, name: &str, server: &str) -> Result<Option<RewindWindow>> {
        self.get(&self.on(
            Some(server),
            &format!("/services/{}/database/rewind", encode(name)),
        ))
        .await
    }

    pub async fn rewind(&self, name: &str, server: &str, at: i64) -> Result<Value> {
        self.call(
            http::Method::POST,
            &self.on(
                Some(server),
                &format!("/services/{}/database/rewind", encode(name)),
            ),
            Some(json!({ "at": at })),
            true,
        )
        .await
    }

    pub async fn switch_writer(&self, name: &str, server: &str) -> Result<Deployment> {
        self.post(
            &format!("/deploy/databases/{}/switch", encode(name)),
            json!({ "server": server }),
        )
        .await
    }

    pub async fn database_connection(&self, name: &str) -> Result<Connection> {
        self.get(&format!("/deploy/databases/{}/connection", encode(name)))
            .await
    }

    pub async fn back_up_on(&self, name: &str, server: &str) -> Result<Value> {
        self.call(
            http::Method::POST,
            &self.on(Some(server), &format!("/services/{name}/backups")),
            Some(json!({})),
            true,
        )
        .await
    }

    pub async fn restore_on(&self, backup: &Backup, server: &str) -> Result<Value> {
        self.call(
            http::Method::POST,
            &self.on(
                Some(server),
                &format!("/services/{}/backups/{}/restore", backup.service, backup.id),
            ),
            Some(json!({})),
            true,
        )
        .await
    }
}
