use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use axum::http::StatusCode;
use serde::{Deserialize, Serialize};

use super::{Certificate, Cluster, Command, DeployState, host_name, rows::{self, Cell, Change, Row, Rows}};
use crate::deploy::reading::RECOVERY;
use innos::{
    error::{AppError, Result},
    vault::copy::Wrap,
};

pub const VERSION: u32 = 1;

/// Tables about these servers, this sign-in or the bucket itself, which a new cluster has its own of.
const LEFT_OUT: [&str; 6] = ["link", "visits", "vault_holders", "vault_keys", "vault_cloud", "backup_target"];
const BY_PERSON: [&str; 4] = ["home_layouts", "windows", "looks", "keyrings"];

/// What a cluster needs to start again on other servers, besides its services' data.
#[derive(Clone, Serialize, Deserialize)]
pub struct Saved {
    pub version: u32,
    pub at: u64,
    pub name: String,
    #[serde(default)]
    pub servers: Vec<String>,
    /// Everything that was installed, also what isn't in the deploy file.
    #[serde(default)]
    pub services: BTreeSet<String>,
    pub keys: BTreeMap<String, String>,
    rows: Rows,
    #[serde(default)]
    pub cluster: Option<State>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub deploy: DeployState,
    #[serde(default)]
    pub certificates: BTreeMap<String, Certificate>,
    #[serde(default)]
    pub acme: Option<String>,
}

impl DeployState {
    /// Without what only made sense on the servers it had.
    fn elsewhere(mut self) -> Self {
        self.retired.clear();
        self.placed.clear();
        self.hurry.clear();
        self.writers.clear();
        self.numbers.clear();
        self.rollouts.clear();
        self.sent.clear();
        self.waiting = None;
        for job in self.jobs.values_mut() {
            job.runs.retain(|run| run.status.finished());
        }
        for disk in self.disks.values_mut() {
            disk.server = None;
            disk.attached = false;
            disk.device = None;
            // The old cluster may still be running, so its machines have to let go of the disks first.
            disk.machines.clear();
        }
        self
    }
}

fn text<'a>(row: &'a Row, column: &str) -> Option<&'a str> {
    match row.get(column) {
        Some(Cell::Text(text)) => Some(text),
        _ => None,
    }
}

fn gone(table: &str, key: &str) -> Change {
    Change { table: table.to_owned(), key: key.to_owned(), row: None }
}

fn table<'a>(rows: &'a Rows, name: &str) -> impl Iterator<Item = (&'a String, &'a Row)> {
    rows.get(name).into_iter().flat_map(|rows| rows.iter()).map(|(key, row)| (key, &**row))
}

impl Saved {
    pub fn people(&self) -> usize {
        table(&self.rows, "users").count()
    }

    /// The same for as long as nothing worth saving again has changed.
    pub fn digest(&self) -> Vec<u8> {
        let mut same = self.clone();
        same.at = 0;
        same.servers.sort();
        if let Some(state) = &mut same.cluster {
            state.deploy.jobs.clear();
        }
        for name in ["dev_tokens", "file_passwords", "windows"] {
            for row in same.rows.get_mut(name).into_iter().flat_map(|rows| Arc::make_mut(rows).values_mut()) {
                let row = Arc::make_mut(row);
                row.remove("last_used_at");
                row.remove("session");
            }
        }
        let all = serde_json::to_vec(&same).unwrap_or_default();
        aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &all).as_ref().to_vec()
    }

    /// The changes that put everyone and everything back beside what's in `now`, and the ids people get instead of the ones they have now.
    ///
    /// Someone who's in both keeps the password they have now, so whoever is restoring can't lock themselves out.
    pub fn changes(&self, now: &Rows, wraps: Vec<Wrap>) -> (Vec<Change>, BTreeMap<String, String>) {
        let mut wanted = self.rows.clone();
        wanted.retain(|name, _| !LEFT_OUT.contains(&name.as_str()));
        let mut removed = Vec::new();
        let mut moved = BTreeMap::new();
        if let Some(people) = wanted.get_mut("users") {
            for (key, row) in Arc::make_mut(people) {
                let same = |mine: &Row| {
                    let named = |row| text(row, "username").map(str::to_lowercase);
                    let cloud = text(mine, "cloud_id").is_some_and(|id| text(row, "cloud_id") == Some(id));
                    cloud || named(mine) == named(row)
                };
                let Some((old, mine)) = table(now, "users").find(|(other, mine)| *other == key || same(mine)) else {
                    continue;
                };
                let row = Arc::make_mut(row);
                for column in ["password_hash", "cloud_id"] {
                    if let Some(cell) = mine.get(column).filter(|cell| **cell != Cell::Null) {
                        row.insert(column.into(), cell.clone());
                    }
                }
                if text(mine, "role") == Some(innos::auth::ADMIN) {
                    row.insert("role".into(), Cell::Text(innos::auth::ADMIN.into()));
                }
                if old != key
                    && let (Some(from), Some(to)) = (text(mine, "id"), text(row, "id"))
                {
                    moved.insert(from.to_owned(), to.to_owned());
                    removed.push(gone("users", old));
                    removed.extend(BY_PERSON.map(|name| gone(name, old)));
                }
            }
        }
        let place = |row: &Row| (row.get("kind").cloned(), row.get("owner").cloned());
        let coming: BTreeMap<&String, _> = table(&wanted, "vaults").map(|(key, row)| (key, place(row))).collect();
        let replaced: BTreeSet<&str> = table(now, "vaults")
            .filter(|(key, row)| {
                let taken = coming.iter().any(|(id, wanted)| id != key && *wanted == place(row));
                taken || text(row, "owner").is_some_and(|owner| moved.contains_key(owner))
            })
            .filter_map(|(_, row)| text(row, "id"))
            .collect();
        for name in ["vaults", "secrets", "vault_keys", "locked_keys"] {
            let column = if name == "vaults" { "id" } else { "vault_id" };
            let theirs = table(now, name).filter(|(_, row)| text(row, column).is_some_and(|id| replaced.contains(id)));
            removed.extend(theirs.map(|(key, _)| gone(name, key)));
        }
        let wraps = wraps.into_iter().map(|wrap| {
            let id = Cell::Text(format!("{}:{}", wrap.vault, wrap.holder));
            Change {
                table: "vault_keys".into(),
                key: rows::key_of(&id),
                row: Some(BTreeMap::from([
                    ("id".to_owned(), id),
                    ("vault_id".to_owned(), Cell::Text(wrap.vault)),
                    ("holder_id".to_owned(), Cell::Text(wrap.holder)),
                    ("sealed".to_owned(), Cell::Blob(wrap.sealed)),
                    ("created_at".to_owned(), Cell::Int(innos::now() as i64)),
                ])),
            }
        });
        removed.extend(rows::everything_as_changes(wanted));
        removed.extend(wraps);
        (removed, moved)
    }
}

impl Cluster {
    /// Everything but the services' data, as it is now. `keys` open the vaults and `services` are what's installed.
    pub async fn save_all(&self, keys: BTreeMap<String, String>, services: BTreeSet<String>) -> Result<Saved> {
        let mut rows = self.local_rows().await?;
        rows.retain(|name, _| !LEFT_OUT.contains(&name.as_str()));
        let running = self.running.read().await.clone();
        let (name, servers, cluster) = match running {
            None => (host_name(), vec![host_name()], None),
            Some(running) => {
                let servers = self.view().await?.map(|view| view.servers).unwrap_or_default();
                let shared = running.shared.borrow();
                let state = State {
                    deploy: shared.deploy.clone().elsewhere(),
                    certificates: shared.traffic.certificates.clone(),
                    acme: shared.traffic.acme.clone(),
                };
                (shared.name.clone(), servers.into_iter().map(|server| server.name).collect(), Some(state))
            }
        };
        Ok(Saved { version: VERSION, at: innos::now(), name, servers, services, keys, rows, cluster })
    }

    pub async fn local_rows(&self) -> Result<Rows> {
        let mirror = self.mirror.get().ok_or_else(|| AppError::internal("this server has no store yet"))?;
        rows::everything(&mirror.pool).await
    }

    pub async fn bring_rows(&self, changes: Vec<Change>) -> Result<()> {
        if self.in_cluster() {
            return self.write(Command::Rows(changes)).await;
        }
        let mirror = self.mirror.get().ok_or_else(|| AppError::internal("this server has no store yet"))?;
        mirror.apply(&changes).await
    }

    /// Goes on with a saved cluster's deploys. From here on its services are started again.
    pub async fn bring_state(&self, state: State) -> Result<()> {
        let behind = self.lacking(&[RECOVERY].into()).await;
        if !behind.is_empty() {
            return Err(crate::failed::servers_behind(&behind));
        }
        if self.deploy_state().await.is_some_and(|now| now.deployed.is_some()) {
            return Err(AppError::Api(StatusCode::CONFLICT, "already_deployed"));
        }
        self.write(Command::Brought(Box::new(state))).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(cells: &[(&str, &str)]) -> Row {
        cells.iter().map(|(name, value)| ((*name).to_owned(), Cell::Text((*value).to_owned()))).collect()
    }

    fn rows(all: Vec<(&str, Vec<Row>)>) -> Rows {
        let keyed = |rows: Vec<Row>| rows.into_iter().map(|row| (rows::key_of(&row["id"]), Arc::new(row))).collect();
        all.into_iter().map(|(name, rows)| (name.to_owned(), Arc::new(keyed(rows)))).collect()
    }

    fn saved(rows: Rows) -> Saved {
        Saved {
            version: VERSION,
            at: 1,
            name: "Lab".into(),
            servers: vec!["nova".into()],
            services: BTreeSet::new(),
            keys: BTreeMap::new(),
            rows,
            cluster: None,
        }
    }

    #[test]
    fn people_come_back_without_locking_out_whoever_restores() {
        let ada = |id, hash, role| row(&[("id", id), ("username", "ada"), ("password_hash", hash), ("role", role)]);
        let copy = saved(rows(vec![
            ("users", vec![ada("old", "before", "standard"), row(&[("id", "kit"), ("username", "kit"), ("password_hash", "k")])]),
            ("vaults", vec![row(&[("id", "v-old"), ("kind", "server"), ("owner", "")])]),
            ("secrets", vec![row(&[("id", "s-old"), ("vault_id", "v-old")])]),
            ("link", vec![row(&[("id", "1"), ("address", "old.innatical.cloud")])]),
        ]));
        let mut now = rows(vec![
            ("users", vec![ada("new", "now", "admin"), row(&[("id", "lin"), ("username", "lin")])]),
            ("vaults", vec![
                row(&[("id", "v-new"), ("kind", "server"), ("owner", "")]),
                row(&[("id", "v-ada"), ("kind", "person"), ("owner", "new")]),
                row(&[("id", "v-lin"), ("kind", "person"), ("owner", "lin")]),
            ]),
            ("secrets", vec![row(&[("id", "s-new"), ("vault_id", "v-new")])]),
        ]);
        let wrap = Wrap { vault: "v-old".into(), holder: "h".into(), sealed: vec![1] };
        let (changes, moved) = copy.changes(&now, vec![wrap]);
        assert_eq!(moved, BTreeMap::from([("new".to_owned(), "old".to_owned())]));
        rows::apply_to(&mut now, &changes);
        let ids = |name: &str| table(&now, name).filter_map(|(_, row)| text(row, "id")).collect::<Vec<_>>();
        assert_eq!(ids("users"), ["kit", "lin", "old"]);
        assert_eq!(ids("vaults"), ["v-lin", "v-old"]);
        assert_eq!(ids("secrets"), ["s-old"]);
        assert_eq!(ids("vault_keys"), ["v-old:h"]);
        assert!(ids("link").is_empty(), "it took over the old link");
        let ada = &now["users"][&rows::key_of(&Cell::Text("old".into()))];
        assert_eq!((text(ada, "password_hash"), text(ada, "role")), (Some("now"), Some("admin")));

        let (again, moved) = copy.changes(&now, Vec::new());
        assert!(moved.is_empty());
        let before = now.clone();
        rows::apply_to(&mut now, &again);
        assert_eq!(now["users"], before["users"]);
    }

    #[test]
    fn a_copy_leaves_the_old_servers_behind() {
        let state = DeployState {
            placed: BTreeMap::from([("web".into(), BTreeSet::from([1, 2]))]),
            naming: BTreeMap::from([("shop".into(), true)]),
            scaled: BTreeMap::from([("web".into(), 4)]),
            disks: BTreeMap::from([(
                "files-data".into(),
                crate::deploy::disks::Disk {
                    server: Some(1),
                    attached: true,
                    ready: true,
                    machines: ["m1".into()].into(),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        };
        let state = state.elsewhere();
        assert!(state.placed.is_empty());
        assert_eq!((state.naming.len(), state.scaled["web"]), (1, 4));
        let disk = &state.disks["files-data"];
        assert_eq!((disk.server, disk.attached, disk.ready), (None, false, true));
        assert!(disk.machines.is_empty(), "it could take the disk from a machine that's still running");
    }

    #[test]
    fn using_a_token_isnt_worth_another_copy() {
        let token = |used: &str| saved(rows(vec![("dev_tokens", vec![row(&[("id", "t"), ("name", "ci"), ("last_used_at", used)])])]));
        assert_eq!(token("1").digest(), token("2").digest());
        assert_ne!(token("1").digest(), saved(Rows::new()).digest());
        assert_eq!(Saved { at: 9, ..token("1") }.digest(), token("1").digest());
    }
}
