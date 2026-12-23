use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use http_body_util::{BodyExt, Full, Limited};
use hyper::{Method, Request, body::Bytes};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::TokioExecutor,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};

use crate::{services::Services, cluster::{Cluster, FolderView, SharedFolder}, tls::write_private};
use innos::{
    accounts::Accounts,
    error::{AppError, Result},
};

const IMAGE: &str = "syncthing/syncthing:2.1.7@sha256:2b71da7c0d0a91a6ae5285ad079226fecc0a365d08b27720e1f7037b018f7546";
const PROJECT: &str = "innos-sync";
const API: &str = "http://127.0.0.1:8384";
pub const PORT: u16 = 22000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub address: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    pub id: String,
    pub label: String,
    pub path: PathBuf,
    pub devices: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wanted {
    pub devices: Vec<Device>,
    pub folders: Vec<Folder>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub state: String,
    pub total: u64,
    pub needed: u64,
    pub errors: u64,
}

pub struct Syncer {
    dir: PathBuf,
    pub files_root: PathBuf,
    services: Arc<Services>,
    http: Client<HttpConnector, Full<Bytes>>,
    key: String,
}

fn compose(home: &Path, key: &str) -> String {
    format!(
        "services:
  syncthing:
    image: {IMAGE}
    network_mode: host
    restart: unless-stopped
    environment:
      PUID: \"0\"
      PGID: \"0\"
      STGUIAPIKEY: \"{key}\"
      STGUIADDRESS: \"127.0.0.1:8384\"
      STNOUPGRADE: \"1\"
    volumes:
      - \"{home}:/var/syncthing\"
      - \"/:/host:rslave\"
",
        home = home.display()
    )
}

pub fn configure(mut config: Value, me: &str, wanted: &Wanted) -> Value {
    let options = &mut config["options"];
    for (name, value) in [
        ("globalAnnounceEnabled", json!(false)),
        ("localAnnounceEnabled", json!(false)),
        ("relaysEnabled", json!(false)),
        ("natEnabled", json!(false)),
        ("urAccepted", json!(-1)),
        ("autoUpgradeIntervalH", json!(0)),
        ("crashReportingEnabled", json!(false)),
        ("listenAddresses", json!([format!("tcp://0.0.0.0:{PORT}")])),
    ] {
        options[name] = value;
    }
    let mut devices: Vec<Value> = config["devices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| d["deviceID"] == me)
        .cloned()
        .collect();
    for device in &wanted.devices {
        devices.push(json!({
            "deviceID": device.id,
            "name": device.name,
            "addresses": [device.address],
            "compression": "metadata",
            "autoAcceptFolders": false,
        }));
    }
    config["devices"] = json!(devices);
    let folders: Vec<Value> = wanted
        .folders
        .iter()
        .map(|folder| {
            let mut sharing = vec![json!({ "deviceID": me })];
            sharing.extend(folder.devices.iter().map(|id| json!({ "deviceID": id })));
            json!({
                "id": folder.id,
                "label": folder.label,
                "path": folder.path,
                "type": "sendreceive",
                "devices": sharing,
                "fsWatcherEnabled": true,
                "rescanIntervalS": 3600,
                "syncOwnership": true,
                "sendOwnership": true,
                "maxConflicts": 10,
                "versioning": {
                    "type": "trashcan",
                    "params": { "cleanoutDays": "14" },
                    "cleanupIntervalS": 3600,
                },
            })
        })
        .collect();
    config["folders"] = json!(folders);
    config
}

impl Syncer {
    pub fn new(data_dir: &Path, files_root: &Path, services: Arc<Services>) -> Result<Self> {
        let dir = data_dir.join("sync");
        std::fs::create_dir_all(dir.join("home"))?;
        let key_path = dir.join("key");
        let key = match std::fs::read_to_string(&key_path) {
            Ok(key) if !key.trim().is_empty() => key.trim().to_owned(),
            _ => {
                let key = crate::visits::random()?;
                write_private(&key_path, &key)?;
                key
            }
        };
        Ok(Self {
            dir,
            files_root: files_root.to_owned(),
            services,
            http: Client::builder(TokioExecutor::new()).build_http(),
            key,
        })
    }

    async fn call(&self, method: Method, path: &str, body: Option<&Value>) -> Result<Value> {
        let request = Request::builder()
            .method(method)
            .uri(format!("{API}{path}"))
            .header("X-API-Key", &self.key)
            .header("content-type", "application/json")
            .body(Full::new(Bytes::from(
                body.map(Value::to_string).unwrap_or_default(),
            )))
            .map_err(AppError::internal)?;
        let response = timeout(Duration::from_secs(20), self.http.request(request))
            .await
            .map_err(|_| AppError::internal("syncthing didn't answer"))?
            .map_err(AppError::internal)?;
        let status = response.status();
        let bytes = Limited::new(response.into_body(), 16 * 1024 * 1024)
            .collect()
            .await
            .map_err(AppError::internal)?
            .to_bytes();
        if !status.is_success() {
            return Err(AppError::internal(format!(
                "syncthing answered {status}: {}",
                String::from_utf8_lossy(&bytes)
            )));
        }
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&bytes).map_err(AppError::internal)
    }

    pub async fn start(&self) -> Result<()> {
        let file = self.dir.join("compose.yaml");
        write_private(&file, &compose(&self.dir.join("home"), &self.key))?;
        self.services
            .system_compose(PROJECT, &file, &["up", "--detach", "--remove-orphans"])
            .await?;
        Ok(())
    }

    pub async fn stop(&self) -> Result<()> {
        let file = self.dir.join("compose.yaml");
        if file.exists() {
            self.services.system_compose(PROJECT, &file, &["down"]).await?;
            std::fs::remove_file(file)?;
        }
        Ok(())
    }

    pub fn started(&self) -> bool {
        self.dir.join("compose.yaml").exists()
    }

    pub async fn device(&self) -> Result<String> {
        let mut last = AppError::internal("syncthing didn't start");
        for _ in 0..30 {
            match self.call(Method::GET, "/rest/system/status", None).await {
                Ok(status) => {
                    if let Some(id) = status["myID"].as_str() {
                        return Ok(id.to_owned());
                    }
                }
                Err(error) => last = error,
            }
            sleep(Duration::from_secs(1)).await;
        }
        Err(last)
    }

    pub async fn apply(&self, me: &str, wanted: &Wanted) -> Result<()> {
        let config = self.call(Method::GET, "/rest/config", None).await?;
        let next = configure(config.clone(), me, wanted);
        if next != config {
            self.call(Method::PUT, "/rest/config", Some(&next)).await?;
        }
        Ok(())
    }

    pub async fn statuses(&self, ids: &[String]) -> BTreeMap<String, Status> {
        let mut found = BTreeMap::new();
        for id in ids {
            let Ok(status) = self
                .call(Method::GET, &format!("/rest/db/status?folder={id}"), None)
                .await
            else {
                continue;
            };
            found.insert(
                id.clone(),
                Status {
                    state: status["state"].as_str().unwrap_or("unknown").to_owned(),
                    total: status["globalBytes"].as_u64().unwrap_or(0),
                    needed: status["needBytes"].as_u64().unwrap_or(0),
                    errors: status["errors"].as_u64().unwrap_or(0)
                        + status["pullErrors"].as_u64().unwrap_or(0),
                },
            );
        }
        found
    }
}

pub type Plan = (Wanted, Vec<(PathBuf, Option<String>)>);

pub fn keepable(real: &Path, homes: &[PathBuf]) -> bool {
    let after = |base: &Path, skip: usize| {
        real.strip_prefix(base)
            .ok()
            .map(|rest| rest.components().skip(skip).collect::<Vec<_>>())
    };
    let bases = homes.iter().map(|home| (home.as_path(), 0)).chain([
        (Path::new("/home"), 1),
        (Path::new("/media"), 0),
        (Path::new("/mnt"), 0),
        (Path::new("/run/media"), 1),
    ]);
    bases.into_iter().any(|(base, skip)| {
        after(base, skip).is_some_and(|rest| {
            !rest.is_empty()
                && rest
                    .iter()
                    .all(|part| !part.as_os_str().to_string_lossy().starts_with('.'))
        })
    })
}

pub fn homes(accounts: &Accounts) -> Vec<PathBuf> {
    accounts
        .list()
        .into_iter()
        .filter_map(|account| account.home.canonicalize().ok())
        .collect()
}

pub fn wanted(view: &FolderView, files_root: &Path, homes: &[PathBuf]) -> Option<Plan> {
    let mine: Vec<(&String, &SharedFolder)> = view
        .folders
        .iter()
        .filter(|(_, folder)| folder.servers.contains(&view.me))
        .collect();
    if mine.is_empty() {
        return None;
    }
    let mut wanted = Wanted::default();
    let mut folders = Vec::new();
    for (id, folder) in mine {
        let host = files_root.join(&folder.path);
        if !keepable(&host.canonicalize().unwrap_or_else(|_| host.clone()), homes) {
            continue;
        }
        let others: Vec<String> = folder
            .servers
            .iter()
            .filter(|server| **server != view.me)
            .filter_map(|server| view.devices.get(server).cloned())
            .collect();
        for server in folder.servers.iter().filter(|s| **s != view.me) {
            let (Some(device), Some((name, address))) =
                (view.devices.get(server), view.members.get(server))
            else {
                continue;
            };
            if !wanted.devices.iter().any(|d| &d.id == device) {
                wanted.devices.push(Device {
                    id: device.clone(),
                    name: name.clone(),
                    address: format!("tcp://{address}:{PORT}"),
                });
            }
        }
        wanted.folders.push(Folder {
            id: id.clone(),
            label: folder.label.clone(),
            path: Path::new("/host").join(host.strip_prefix("/").unwrap_or(&host)),
            devices: others,
        });
        folders.push((host, folder.owner.clone()));
    }
    Some((wanted, folders))
}

fn owner_ids(name: &str) -> Option<(u32, u32)> {
    let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
    passwd.lines().find_map(|line| {
        let fields: Vec<&str> = line.split(':').collect();
        (fields.first() == Some(&name))
            .then(|| Some((fields.get(2)?.parse().ok()?, fields.get(3)?.parse().ok()?)))?
    })
}

pub fn owner_name(uid: u32) -> Option<String> {
    let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
    passwd.lines().find_map(|line| {
        let fields: Vec<&str> = line.split(':').collect();
        (fields.get(2).and_then(|id| id.parse::<u32>().ok()) == Some(uid))
            .then(|| fields[0].to_owned())
    })
}

fn prepare(path: &Path, owner: Option<&str>) -> Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    std::fs::create_dir_all(path)?;
    if let Some((uid, gid)) = owner.and_then(owner_ids) {
        std::os::unix::fs::chown(path, Some(uid), Some(gid))?;
    }
    Ok(())
}

pub async fn keep_folders(
    cluster: Arc<Cluster>,
    syncer: Arc<Syncer>,
    files_root: PathBuf,
    accounts: Accounts,
) {
    let mut applied: Option<Wanted> = None;
    let mut shown = String::new();
    loop {
        sleep(Duration::from_secs(5)).await;
        let plan = match cluster.folder_view().await {
            Some(view) => wanted(&view, &files_root, &homes(&accounts)).map(|plan| (view, plan)),
            None => None,
        };
        let Some((view, (wanted, folders))) = plan else {
            if syncer.started() {
                if let Err(error) = syncer.stop().await {
                    tracing::warn!(%error, "stopping folder sync");
                }
                applied = None;
            }
            continue;
        };
        let result = async {
            if !syncer.started() {
                syncer.start().await?;
                applied = None;
            }
            let device = syncer.device().await?;
            if view.devices.get(&view.me) != Some(&device) {
                cluster.set_sync_device(view.me, &device).await?;
            }
            for (path, owner) in &folders {
                prepare(path, owner.as_deref())?;
            }
            if applied.as_ref() != Some(&wanted) {
                syncer.apply(&device, &wanted).await?;
                applied = Some(wanted);
            }
            Ok::<_, AppError>(())
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(%error, "keeping folders in sync");
            applied = None;
        }
        let mine: Vec<String> = view
            .folders
            .iter()
            .filter(|(_, f)| f.servers.contains(&view.me))
            .map(|(id, _)| id.clone())
            .collect();
        let now = serde_json::to_string(&syncer.statuses(&mine).await).unwrap_or_default();
        if now != shown {
            shown = now;
            innos::changes::emit(&["folders"]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_syncthing_to_the_cluster_and_shares_the_wanted_folders() {
        let config = json!({
            "options": { "globalAnnounceEnabled": true, "relaysEnabled": true, "urAccepted": 0 },
            "devices": [{ "deviceID": "ME" }, { "deviceID": "STRANGER" }],
            "folders": [{ "id": "old" }],
        });
        let wanted = Wanted {
            devices: vec![Device {
                id: "NAS".into(),
                name: "nas".into(),
                address: "tcp://10.0.0.3:22000".into(),
            }],
            folders: vec![Folder {
                id: "photos".into(),
                label: "Photos".into(),
                path: "/host/home/ada/Photos".into(),
                devices: vec!["NAS".into()],
            }],
        };
        let next = configure(config, "ME", &wanted);
        assert_eq!(next["options"]["globalAnnounceEnabled"], false);
        assert_eq!(next["options"]["relaysEnabled"], false);
        assert_eq!(next["options"]["urAccepted"], -1);
        let devices: Vec<_> = next["devices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["deviceID"].clone())
            .collect();
        assert_eq!(devices, [json!("ME"), json!("NAS")]);
        assert_eq!(next["folders"].as_array().unwrap().len(), 1);
        assert_eq!(next["folders"][0]["path"], "/host/home/ada/Photos");
        assert_eq!(next["folders"][0]["devices"].as_array().unwrap().len(), 2);
        assert_eq!(next["folders"][0]["syncOwnership"], true);
    }
}

#[cfg(test)]
mod planning {
    use super::*;

    #[test]
    fn only_keeps_personal_folders_and_drives() {
        let homes = [PathBuf::from("/srv/people/ada")];
        for path in [
            "/home/ada/Photos",
            "/home/ada/Photos/Trip",
            "/srv/people/ada/Music",
            "/media/backup",
            "/mnt/nas/Shows",
            "/run/media/ada/stick",
        ] {
            assert!(keepable(Path::new(path), &homes), "{path}");
        }
        for path in [
            "/",
            "/etc",
            "/var/lib/docker",
            "/home",
            "/home/ada",
            "/home/ada/.ssh",
            "/home/ada/Code/.git",
            "/srv/people/ada",
            "/srv/people",
            "/media",
            "/run/media/ada",
            "/root/Documents",
        ] {
            assert!(!keepable(Path::new(path), &homes), "{path}");
        }
    }

    #[test]
    fn plans_only_this_servers_folders_and_its_partners() {
        let view = FolderView {
            me: 1,
            folders: BTreeMap::from([
                (
                    "photos".to_owned(),
                    SharedFolder {
                        path: "home/ada/Photos".into(),
                        label: "Photos".into(),
                        servers: vec![1, 2],
                        owner: Some("ada".into()),
                    },
                ),
                (
                    "other".to_owned(),
                    SharedFolder {
                        path: "srv/other".into(),
                        label: "other".into(),
                        servers: vec![2, 3],
                        owner: None,
                    },
                ),
            ]),
            devices: BTreeMap::from([(1, "ME".into()), (2, "NAS".into()), (3, "PI".into())]),
            members: BTreeMap::from([
                (1, ("tower".into(), "10.0.0.2".into())),
                (2, ("nas".into(), "10.0.0.3".into())),
                (3, ("pi".into(), "10.0.0.4".into())),
            ]),
        };
        let (wanted, folders) = wanted(&view, Path::new("/"), &[]).unwrap();
        assert_eq!(wanted.folders.len(), 1);
        assert_eq!(
            wanted.folders[0].path,
            PathBuf::from("/host/home/ada/Photos")
        );
        assert_eq!(wanted.folders[0].devices, ["NAS"]);
        assert_eq!(wanted.devices.len(), 1);
        assert_eq!(wanted.devices[0].address, "tcp://10.0.0.3:22000");
        assert_eq!(
            folders,
            [(PathBuf::from("/home/ada/Photos"), Some("ada".into()))]
        );
        let lonely = FolderView { me: 4, ..view };
        assert!(super::wanted(&lonely, Path::new("/"), &[]).is_none());
    }
}
