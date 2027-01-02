use std::collections::HashMap;

use futures::future::join_all;
use http::Method;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::{
    Api, AuditLog, Backup, Copies, DevToken, Grant, Job, NativeApp, NewPerson, NewToken, People,
    Result, Roles, Schedule, Server, Service,
};

pub(crate) fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

impl Api {
    pub fn me(&self) -> Option<String> {
        self.me.read().unwrap().clone()
    }

    pub fn on(&self, server: Option<&str>, path: &str) -> String {
        let me = self.me.read().unwrap().clone();
        match server {
            Some(server) if Some(server) != me.as_deref() => format!("/servers/{server}{path}"),
            _ => path.to_owned(),
        }
    }

    fn at(&self, name: &str, path: &str) -> String {
        let server = self.placement.read().unwrap().get(name).cloned();
        self.on(server.as_deref(), path)
    }

    pub async fn servers(&self) -> Result<Vec<Server>> {
        let listed: Value = self.get("/servers").await?;
        Ok(serde_json::from_value(listed).unwrap_or_default())
    }

    async fn everywhere<T: DeserializeOwned>(
        &self,
        path: &str,
    ) -> Result<Vec<(T, Option<Server>)>> {
        let servers = self.servers().await.unwrap_or_default();
        *self.me.write().unwrap() = servers.iter().find(|s| s.me).map(|s| s.id.clone());
        if servers.len() < 2 {
            let items: Vec<T> = self.get(path).await?;
            return Ok(items.into_iter().map(|item| (item, None)).collect());
        }
        let reachable: Vec<Server> = servers
            .into_iter()
            .filter(|s| s.me || s.health != "down")
            .collect();
        let lists = join_all(reachable.iter().map(|server| {
            let path = self.on(Some(&server.id), path);
            async move { self.get::<Vec<T>>(&path).await.unwrap_or_default() }
        }))
        .await;
        Ok(lists
            .into_iter()
            .zip(reachable)
            .flat_map(|(items, server)| {
                items
                    .into_iter()
                    .map(move |item| (item, Some(server.clone())))
            })
            .collect())
    }

    pub async fn services(&self) -> Result<Vec<Service>> {
        let mut services: Vec<Service> = self
            .everywhere::<Service>("/services")
            .await?
            .into_iter()
            .map(|(mut service, server)| {
                service.server = server.as_ref().map(|s| s.id.clone());
                service.server_name = server.map(|s| s.name);
                service
            })
            .collect();
        let mut seen = std::collections::HashSet::new();
        if services.iter().any(|service| !seen.insert(service.name.clone())) {
            let jobs = self.jobs().await.unwrap_or_default();
            services.retain(|service| {
                !jobs.iter().any(|job| {
                    job.action == "move"
                        && !job.done
                        && job.name == service.name
                        && job.server == service.server
                })
            });
        }
        let mut placement = self.placement.write().unwrap();
        placement.clear();
        for service in &services {
            if let Some(server) = &service.server {
                placement
                    .entry(service.name.clone())
                    .or_insert_with(|| server.clone());
            }
        }
        Ok(services)
    }

    pub async fn jobs(&self) -> Result<Vec<Job>> {
        Ok(self
            .everywhere::<Job>("/jobs")
            .await?
            .into_iter()
            .map(|(mut job, server)| {
                job.server = server.map(|s| s.id);
                job
            })
            .collect())
    }

    pub async fn backups(&self) -> Result<Vec<Backup>> {
        let mut merged: Vec<Backup> = Vec::new();
        let mut index: HashMap<(String, String), usize> = HashMap::new();
        for (mut backup, server) in self.everywhere::<Backup>("/backups").await? {
            let named = server.map(|s| crate::Named {
                id: s.id,
                name: s.name,
            });
            match index.get(&(backup.service.clone(), backup.id.clone())) {
                Some(&i) => merged[i].servers.extend(named),
                None => {
                    backup.servers.extend(named);
                    index.insert((backup.service.clone(), backup.id.clone()), merged.len());
                    merged.push(backup);
                }
            }
        }
        merged.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(merged)
    }

    pub async fn back_up(&self, name: &str) -> Result<Value> {
        self.call(
            Method::POST,
            &self.at(name, &format!("/services/{name}/backups")),
            Some(json!({})),
            true,
        )
        .await
    }

    pub async fn restore(&self, backup: &Backup) -> Result<Value> {
        let path = format!("/services/{}/backups/{}/restore", backup.service, backup.id);
        let running = self.placement.read().unwrap().get(&backup.service).cloned();
        let server = match running {
            Some(running) if backup.servers.iter().any(|s| s.id == running) => Some(running),
            _ => backup.servers.first().map(|s| s.id.clone()),
        };
        let path = match server {
            Some(server) => self.on(Some(&server), &path),
            None => self.at(&backup.service, &path),
        };
        self.call(Method::POST, &path, Some(json!({})), true).await
    }

    pub async fn delete_backup(&self, backup: &Backup) -> Result<()> {
        let path = format!("/services/{}/backups/{}", backup.service, backup.id);
        if backup.servers.is_empty() {
            let _: Value = self.delete(&self.at(&backup.service, &path)).await?;
            return Ok(());
        }
        for result in join_all(backup.servers.iter().map(|s| {
            let path = self.on(Some(&s.id), &path);
            async move { self.delete::<Value>(&path).await }
        }))
        .await
        {
            result?;
        }
        Ok(())
    }

    pub async fn schedule(&self) -> Result<Schedule> {
        self.get("/backups/schedule").await
    }

    pub async fn set_schedule(&self, schedule: Schedule) -> Result<Value> {
        self.put("/backups/schedule", schedule).await
    }

    pub async fn backup_copies(&self) -> Result<Copies> {
        self.get("/backups/copies").await
    }

    pub async fn set_backup_copies(&self, copies: u32) -> Result<Value> {
        self.put("/backups/copies", json!({ "copies": copies }))
            .await
    }

    pub async fn people(&self) -> Result<People> {
        self.get("/people").await
    }

    pub async fn add_person(&self, person: &NewPerson) -> Result<Value> {
        self.post("/people", person).await
    }

    pub async fn set_role(&self, id: &str, role: &str, confirm: Option<&str>) -> Result<Value> {
        let mut body = json!({ "role": role });
        if let Some(confirm) = confirm {
            body["confirm"] = json!(confirm);
        }
        self.put(&format!("/people/{}", encode(id)), body).await
    }

    pub async fn remove_person(&self, id: &str) -> Result<Value> {
        self.delete(&format!("/people/{}", encode(id))).await
    }

    pub async fn roles(&self) -> Result<Roles> {
        self.get("/roles").await
    }

    pub async fn save_role(&self, name: &str, permissions: &[String], note: &str) -> Result<Value> {
        let body = json!({ "permissions": permissions, "note": note });
        self.put(&format!("/roles/{}", encode(name)), body).await
    }

    pub async fn delete_role(&self, name: &str) -> Result<Value> {
        self.delete(&format!("/roles/{}", encode(name))).await
    }

    pub async fn give_roles(&self, id: &str, roles: &[Grant]) -> Result<Value> {
        self.put(&format!("/people/{}/roles", encode(id)), json!({ "roles": roles }))
            .await
    }

    /// Gives roles to everyone who has an organization role on innaticalCloud.
    pub async fn give_organization_roles(&self, id: &str, roles: &[Grant]) -> Result<Value> {
        self.put(&format!("/roles/organization/{}", encode(id)), json!({ "roles": roles }))
            .await
    }

    pub async fn audit(&self, who: Option<&str>, until: Option<i64>, limit: u32) -> Result<AuditLog> {
        let mut path = format!("/audit?limit={limit}");
        if let Some(who) = who {
            path += &format!("&who={}", encode(who));
        }
        if let Some(until) = until {
            path += &format!("&until={until}");
        }
        self.get(&path).await
    }

    pub async fn act(&self, name: &str, action: &str) -> Result<Value> {
        self.call(
            Method::POST,
            &self.at(name, &format!("/services/{name}/{action}")),
            None,
            false,
        )
        .await
    }

    pub async fn set_access(&self, name: &str, access: &crate::Access) -> Result<Value> {
        self.put(&self.at(name, &format!("/services/{name}/access")), access)
            .await
    }

    pub async fn move_service(&self, name: &str, from: &str, to: &str) -> Result<Value> {
        self.call(
            Method::POST,
            &self.on(Some(to), &format!("/services/{name}/move-here")),
            Some(json!({ "from": from })),
            true,
        )
        .await
    }

    pub async fn remove_service(&self, name: &str, delete_volumes: bool) -> Result<Value> {
        self.call(
            Method::DELETE,
            &self.at(name, &format!("/services/{name}")),
            Some(json!({ "delete_volumes": delete_volumes })),
            true,
        )
        .await
    }

    pub async fn site_entries(&self, server: Option<&str>) -> Result<crate::SiteEntries> {
        self.get(&self.on(server, "/sites/entry")).await
    }

    pub async fn set_up_entry(&self, server: Option<&str>) -> Result<crate::SiteEntries> {
        self.post(&self.on(server, "/sites/entry"), json!({})).await
    }

    pub async fn install(&self, body: Value, server: Option<&str>) -> Result<Value> {
        self.call(Method::POST, &self.on(server, "/services"), Some(body), true)
            .await
    }

    pub async fn home(&self) -> Result<Value> {
        self.get("/home").await
    }

    pub async fn account(&self) -> Result<crate::AccountView> {
        self.get("/account").await
    }

    pub async fn change_password(&self, current: &str, password: &str) -> Result<Value> {
        self.put("/account/password", json!({ "current": current, "password": password })).await
    }

    pub async fn signed_in_devices(&self) -> Result<Vec<crate::SignedInDevice>> {
        self.get("/account/sessions").await
    }

    pub async fn sign_out_device(&self, id: &str) -> Result<Value> {
        self.delete(&format!("/account/sessions/{id}")).await
    }

    pub async fn sign_out_other_devices(&self) -> Result<Value> {
        self.delete("/account/sessions").await
    }

    pub async fn set_account(
        &self,
        name: &str,
        create: bool,
        password: Option<&str>,
    ) -> Result<Value> {
        self.put(
            "/account",
            json!({ "name": name, "create": create, "password": password }),
        )
        .await
    }

    pub async fn set_home(&self, home: Value) -> Result<Value> {
        self.put("/home", home).await
    }

    pub async fn store(&self) -> Result<crate::Store> {
        let (services, desktop) = futures::join!(
            self.get::<crate::Store>("/store/services"),
            self.get::<crate::Store>("/store/desktop")
        );
        let mut store = desktop?;
        store.services = match services {
            Ok(listed) => listed.services,
            Err(error) if error.code == "store_unavailable" => return Err(error),
            Err(_) => Vec::new(),
        };
        Ok(store)
    }

    pub async fn linux(&self) -> Result<crate::LinuxStatus> {
        self.get("/linux").await
    }

    pub async fn search_linux(&self, query: &str) -> Result<crate::LinuxFound> {
        self.get(&format!("/linux/search?q={}", encode(query))).await
    }

    pub async fn install_linux(&self, id: &str, name: Option<&str>, icon: Option<&str>, download: bool) -> Result<Value> {
        self.post(&format!("/linux/{}", encode(id)), json!({ "name": name, "icon": icon, "download": download })).await
    }

    pub async fn pause_linux(&self, id: &str) -> Result<Value> {
        self.post(&format!("/linux/{}/pause", encode(id)), json!({})).await
    }

    pub async fn resume_linux(&self, id: &str) -> Result<Value> {
        self.post(&format!("/linux/{}/resume", encode(id)), json!({})).await
    }

    pub async fn cancel_linux(&self, id: &str) -> Result<Value> {
        self.post(&format!("/linux/{}/cancel", encode(id)), json!({})).await
    }

    pub async fn remove_linux(&self, id: &str) -> Result<Value> {
        self.delete(&format!("/linux/{}", encode(id))).await
    }

    pub async fn update_linux(&self, id: &str) -> Result<Value> {
        self.post(&format!("/linux/{}/update", encode(id)), json!({})).await
    }

    pub async fn check_linux(&self) -> Result<Value> {
        self.post("/linux/check", json!({})).await
    }

    pub async fn linux_app(&self, id: &str) -> Result<crate::LinuxDetail> {
        self.get(&format!("/linux/app/{}", encode(id))).await
    }

    pub async fn dismiss_linux(&self, id: &str) -> Result<Value> {
        self.post(&format!("/linux/{}/dismiss", encode(id)), json!({})).await
    }

    pub async fn change_version(&self, name: &str, body: Value) -> Result<Value> {
        self.call(
            Method::PUT,
            &self.at(name, &format!("/services/{name}/version")),
            Some(body),
            true,
        )
        .await
    }

    pub async fn change_domain(&self, name: &str, body: Value) -> Result<Value> {
        self.call(
            Method::PUT,
            &self.at(name, &format!("/services/{name}/domain")),
            Some(body),
            true,
        )
        .await
    }

    pub async fn change_settings(&self, name: &str, body: Value) -> Result<Value> {
        self.call(
            Method::PUT,
            &self.at(name, &format!("/services/{name}/settings")),
            Some(body),
            true,
        )
        .await
    }

    pub async fn found(&self) -> Result<crate::Found> {
        self.get("/found").await
    }

    pub async fn bring_in(&self, project: &str, name: &str, embed: bool) -> Result<Value> {
        self.call(
            Method::POST,
            &format!("/found/{}/import", encode(project)),
            Some(json!({ "name": name, "embed": embed })),
            true,
        )
        .await
    }

    pub async fn create_cluster(&self, name: &str) -> Result<crate::ClusterState> {
        self.post("/cluster", json!({ "name": name })).await
    }

    pub async fn join_cluster(&self, token: &str) -> Result<crate::ClusterState> {
        self.post("/cluster/join", json!({ "token": token })).await
    }

    pub async fn cluster_token(&self) -> Result<crate::ClusterToken> {
        self.get("/cluster/token").await
    }

    pub async fn rotate_cluster_token(&self) -> Result<crate::ClusterToken> {
        self.post("/cluster/token", json!({})).await
    }

    pub async fn remove_cluster_server(&self, id: &str) -> Result<Value> {
        self.delete(&format!("/cluster/servers/{id}")).await
    }

    pub async fn recover_cluster(&self) -> Result<crate::ClusterState> {
        self.post("/cluster/recover", json!({})).await
    }

    pub async fn leave_cluster(&self) -> Result<crate::ClusterState> {
        self.post("/cluster/leave", json!({})).await
    }

    pub async fn set_primary(&self, server: Option<&str>) -> Result<crate::ClusterState> {
        self.put("/cluster/primary", json!({ "server": server }))
            .await
    }

    pub async fn set_witness(&self, server: &str, witness: bool) -> Result<crate::ClusterState> {
        self.put(
            &format!("/cluster/servers/{server}/witness"),
            json!({ "witness": witness }),
        )
        .await
    }

    pub async fn set_server_labels(
        &self,
        server: &str,
        set: &crate::ServerLabels,
    ) -> Result<crate::ClusterState> {
        self.put(&format!("/cluster/servers/{server}/labels"), json!(set))
            .await
    }

    pub async fn set_server_empty(&self, server: &str, empty: bool) -> Result<crate::ClusterState> {
        self.put(&format!("/cluster/servers/{server}/empty"), json!({ "empty": empty })).await
    }

    pub async fn server_emptying(&self, server: &str) -> Result<crate::Emptying> {
        self.get(&format!("/cluster/servers/{server}/empty")).await
    }

    pub async fn add_cluster_server(
        &self,
        address: &str,
        code: &str,
    ) -> Result<crate::ClusterState> {
        self.post(
            "/cluster/servers",
            json!({ "address": address, "code": code }),
        )
        .await
    }

    pub async fn secrets_status(&self) -> Result<crate::SecretsStatus> {
        self.get("/secrets").await
    }

    pub async fn secrets(&self, vault: &str) -> Result<Vec<crate::SecretSummary>> {
        self.get(&format!("/secrets/{vault}")).await
    }

    pub async fn secret(&self, vault: &str, id: &str) -> Result<crate::Secret> {
        self.get(&format!("/secrets/{vault}/{}", encode(id))).await
    }

    pub async fn create_secret(&self, vault: &str, secret: &crate::Secret) -> Result<Value> {
        self.post(&format!("/secrets/{vault}"), secret).await
    }

    pub async fn change_secret(
        &self,
        vault: &str,
        id: &str,
        secret: &crate::Secret,
    ) -> Result<Value> {
        self.put(&format!("/secrets/{vault}/{}", encode(id)), secret)
            .await
    }

    pub async fn delete_secret(&self, vault: &str, id: &str) -> Result<Value> {
        self.delete(&format!("/secrets/{vault}/{}", encode(id)))
            .await
    }

    pub async fn create_vault(&self, title: &str, deploys: bool) -> Result<crate::NamedVault> {
        self.post("/vaults", json!({ "title": title, "deploys": deploys })).await
    }

    pub async fn change_vault(&self, name: &str, change: Value) -> Result<crate::NamedVault> {
        self.put(&format!("/vaults/{}", encode(name)), change).await
    }

    pub async fn delete_vault(&self, name: &str) -> Result<()> {
        self.delete::<Value>(&format!("/vaults/{}", encode(name)))
            .await
            .map(|_| ())
    }

    pub async fn vault_people(&self) -> Result<Vec<crate::VaultPerson>> {
        self.get("/vaults/people").await
    }

    pub async fn unlock_vault(&self, vault: &str) -> Result<crate::Url> {
        self.post(&format!("/secrets/{vault}/unlock"), json!({}))
            .await
    }

    pub async fn native(&self) -> Result<Vec<NativeApp>> {
        self.get("/native").await
    }

    pub async fn install_native(&self, bytes: Vec<u8>) -> Result<NativeApp> {
        self.upload("/native", bytes).await
    }

    pub async fn native_view(
        &self,
        id: &str,
        route: &str,
        state: Option<&str>,
        event: Option<Value>,
        locale: Value,
    ) -> Result<crate::NativeScreen> {
        let mut body = json!({ "route": route, "state": state, "locale": locale });
        if let Some(event) = event {
            body["event"] = event;
        }
        self.post(&format!("/native/{}/view", encode(id)), body)
            .await
    }

    pub async fn native_widget(&self, id: &str, name: &str, size: &str, locale: Value) -> Result<crate::NativeWidgetView> {
        self.post(
            &format!("/native/{}/widgets/{}", encode(id), encode(name)),
            json!({ "size": size, "locale": locale }),
        )
        .await
    }

    pub async fn native_widget_event(&self, id: &str, name: &str, mut event: Value, locale: Value) -> Result<crate::NativeWidgetReply> {
        event["locale"] = locale;
        self.post(&format!("/native/{}/widgets/{}/event", encode(id), encode(name)), event)
            .await
    }

    pub async fn remove_native(&self, id: &str, delete_data: bool) -> Result<Value> {
        self.send(
            Method::DELETE,
            &format!("/native/{id}"),
            Some(json!({ "delete_data": delete_data })),
        )
        .await
    }

    /// Waits for the next areas that changed on a server after `seq`, which tells views what to refetch.
    pub async fn changes(&self, server: Option<&str>, since: Option<(&str, u64)>) -> Result<crate::Changes> {
        let query = since.map_or(String::new(), |(epoch, seq)| format!("?epoch={}&after={seq}", encode(epoch)));
        self.get(&self.on(server, &format!("/changes{query}"))).await
    }

    pub async fn dev_tokens(&self) -> Result<Vec<DevToken>> {
        self.get("/dev/tokens").await
    }

    pub async fn create_dev_token(&self, name: &str) -> Result<NewToken> {
        self.post("/dev/tokens", json!({ "name": name })).await
    }

    /// Makes a token that only reaches what `grant` says. Without a role it can deploy that project.
    pub async fn create_dev_token_for(&self, name: &str, grant: &Grant) -> Result<NewToken> {
        let body = match grant.role.is_empty() {
            true => json!({ "name": name, "project": grant.project }),
            false => json!({ "name": name, "roles": [grant] }),
        };
        self.post("/dev/tokens", body).await
    }

    pub async fn delete_dev_token(&self, id: &str) -> Result<Value> {
        self.delete(&format!("/dev/tokens/{id}")).await
    }
}

impl Api {
    pub async fn terminals(&self, server: Option<&str>) -> Result<Vec<crate::TerminalSession>> {
        self.get(&self.on(server, "/terminals")).await
    }

    pub async fn open_terminal(&self, server: Option<&str>, cols: u16, rows: u16) -> Result<crate::TerminalSession> {
        self.post(&self.on(server, "/terminals"), json!({ "cols": cols, "rows": rows })).await
    }

    pub async fn close_terminal(&self, server: Option<&str>, id: &str) -> Result<()> {
        self.delete::<Value>(&self.on(server, &format!("/terminals/{}", encode(id)))).await.map(drop)
    }

    async fn terminal_ticket(&self) -> Result<String> {
        #[derive(serde::Deserialize)]
        struct Ticket {
            ticket: String,
        }
        let ticket: Ticket = self.post("/terminals/ticket", Value::Null).await?;
        Ok(encode(&ticket.ticket))
    }

    /// Where to open a session in a service's container. It works once.
    pub async fn exec_socket(&self, server: Option<&str>) -> Result<String> {
        let ticket = self.terminal_ticket().await?;
        let path = self.on(server, "/terminals/exec");
        Ok(self.url(&format!("/api{path}?ticket={ticket}")))
    }

    /// Where to open one connection to a service's port. It works once.
    pub async fn forward_socket(&self) -> Result<String> {
        let ticket = self.terminal_ticket().await?;
        Ok(self.url(&format!("/api/terminals/forward?ticket={ticket}")))
    }

    pub async fn terminal_socket(&self, server: Option<&str>, id: &str, cols: u16, rows: u16) -> Result<String> {
        let ticket = self.terminal_ticket().await?;
        let path = self.on(server, &format!("/terminals/{}/socket", encode(id)));
        let url = self.url(&format!("/api{path}?ticket={ticket}&cols={cols}&rows={rows}"));
        Ok(match url.split_once("://") {
            Some(("https", rest)) => format!("wss://{rest}"),
            Some(("http", rest)) => format!("ws://{rest}"),
            _ => url,
        })
    }
}
