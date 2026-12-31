use std::{
    collections::BTreeMap,
    env, fs, io,
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
};

use serde::Deserialize;

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub listen: Option<SocketAddr>,
    pub data_dir: PathBuf,
    pub files_root: PathBuf,
    pub docker_socket: PathBuf,
    pub api_url: String,
    pub desktop_local: Option<PathBuf>,
    pub listen_local: SocketAddr,
    pub listen_tailnet: SocketAddr,
    pub lan_ip: Option<Ipv4Addr>,
    pub relay_connect: Option<String>,
    pub relay_ca: Option<PathBuf>,
    pub direct_connections: bool,
    pub metadata_for_services: bool,
    pub server_ports_for_services: bool,
    pub stun: Option<String>,
    pub dev_ca: Option<PathBuf>,
    pub cluster_listen: SocketAddr,
    pub cluster_advertise: Option<String>,
    pub control_socket: PathBuf,
    pub desktop_user: Option<String>,
    pub admin_socket: PathBuf,
    pub seat_dir: PathBuf,
    pub witness: bool,
    pub zone: Option<String>,
    pub labels: BTreeMap<String, String>,
    pub cluster: Option<ClusterSetup>,
    pub cloud: Option<CloudSetup>,
    pub developer_token: Option<String>,
    pub tailscale_auth_key: Option<String>,
    pub entry: bool,
    pub entry_ports: bool,
    pub setup_code: Option<String>,
    pub backups: Option<BackupSetup>,
    pub alert_webhook: Option<String>,
    pub secrets: BTreeMap<String, String>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupSetup {
    pub endpoint: String,
    #[serde(default = "any_region")]
    pub region: String,
    pub bucket: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub path_style: bool,
    pub access_key: String,
    pub secret_key: String,
    pub key: Option<String>,
}

fn any_region() -> String {
    "auto".into()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudSetup {
    pub owner: String,
    pub address: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClusterSetup {
    #[serde(default)]
    pub name: String,
    pub secret: String,
    pub join: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: Some(([0, 0, 0, 0], 8090).into()),
            data_dir: "/var/lib/innos".into(),
            files_root: "/".into(),
            docker_socket: "/var/run/docker.sock".into(),
            api_url: "https://api.innatical.com".into(),
            desktop_local: None,
            listen_local: ([0, 0, 0, 0], 443).into(),
            listen_tailnet: ([127, 0, 0, 1], 8092).into(),
            lan_ip: None,
            relay_connect: None,
            relay_ca: None,
            direct_connections: true,
            metadata_for_services: false,
            server_ports_for_services: false,
            stun: None,
            dev_ca: None,
            cluster_listen: ([0, 0, 0, 0], 8091).into(),
            cluster_advertise: None,
            control_socket: crate::vault::socket::DEFAULT_PATH.into(),
            desktop_user: None,
            admin_socket: crate::front::ADMIN_SOCKET.into(),
            seat_dir: crate::seats::DIR.into(),
            witness: false,
            zone: None,
            labels: BTreeMap::new(),
            cluster: None,
            cloud: None,
            developer_token: None,
            tailscale_auth_key: None,
            entry: false,
            entry_ports: false,
            setup_code: None,
            backups: None,
            alert_webhook: None,
            secrets: BTreeMap::new(),
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, String> {
        let mut config = match fs::read(path) {
            Ok(data) => {
                serde_json::from_slice(&data).map_err(|e| format!("{}: {e}", path.display()))?
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        if let Some(url) = env::var("INNOS_API_URL").ok().filter(|url| !url.is_empty()) {
            config.api_url = url;
        }
        if let Some(target) = env::var("INNOS_RELAY_CONNECT")
            .ok()
            .filter(|target| !target.is_empty())
        {
            config.relay_connect = Some(target);
        }
        if let Some(server) = env::var("INNOS_STUN").ok().filter(|server| !server.is_empty()) {
            config.stun = Some(server);
        }
        if let Some(path) = env::var_os("INNOS_DEV_CA").filter(|path| !path.is_empty()) {
            config.dev_ca = Some(path.into());
        }
        if let Some(dir) = env::var_os("INNOS_DESKTOP_LOCAL").filter(|dir| !dir.is_empty()) {
            config.desktop_local = Some(dir.into());
        }
        if let Some(address) = env::var("INNOS_CLUSTER_ADVERTISE")
            .ok()
            .filter(|address| !address.is_empty())
        {
            config.cluster_advertise = Some(address);
        }
        Ok(config)
    }
}
