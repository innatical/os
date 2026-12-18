use std::{collections::HashMap, process::Command, sync::Arc};

use axum::{
    Extension, Json, Router,
    http::StatusCode,
    routing::{get, post, put},
};
use innos::{
    api::{Person, Server, SignedIn},
    error::{AppError, Result as Answer},
    seats::Seat,
};

use serde::{Deserialize, Serialize};

#[derive(Serialize, Default, Debug, PartialEq)]
pub struct Network {
    pub managed: bool,
    pub wifi: Wifi,
    pub connection: Option<Connection>,
    pub wired: Vec<Wired>,
    pub networks: Vec<WifiNetwork>,
}

#[derive(Serialize, Default, Debug, PartialEq)]
pub struct Wifi {
    pub present: bool,
    pub enabled: bool,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct Connection {
    pub kind: &'static str,
    pub name: String,
    pub address: Option<String>,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct Wired {
    pub device: String,
    pub connected: bool,
    pub address: Option<String>,
}

#[derive(Serialize, Debug, PartialEq, Clone)]
pub struct WifiNetwork {
    pub ssid: String,
    pub signal: u8,
    pub secure: bool,
    pub connected: bool,
    pub known: bool,
}

#[derive(Deserialize)]
pub struct Toggle {
    pub enabled: bool,
}

#[derive(Deserialize)]
pub struct Join {
    pub ssid: String,
    pub password: Option<String>,
}

#[derive(Deserialize)]
pub struct Forget {
    pub ssid: String,
}

#[derive(Debug, PartialEq)]
pub enum Failure {
    Unmanaged,
    InvalidSsid,
    InvalidPassword,
    WrongPassword,
    ConnectFailed,
    Other(String),
}

impl Failure {
    pub fn code(&self) -> &'static str {
        match self {
            Failure::Unmanaged => "unmanaged",
            Failure::InvalidSsid => "invalid_ssid",
            Failure::InvalidPassword => "invalid_password",
            Failure::WrongPassword => "wrong_password",
            Failure::ConnectFailed => "connect_failed",
            Failure::Other(_) => "network_failed",
        }
    }
}

#[derive(Debug, PartialEq)]
struct Device {
    name: String,
    kind: String,
    state: String,
    connection: String,
}

impl Device {
    fn connected(&self) -> bool {
        self.state == "connected" || self.state.starts_with("connected ")
    }
}

fn nmcli(args: &[&str]) -> Result<String, String> {
    let output = Command::new("nmcli")
        .args(args)
        .env("LC_ALL", "C")
        .output()
        .map_err(|e| e.to_string())?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        Err(if stderr.is_empty() {
            format!("nmcli failed: {}", output.status)
        } else {
            stderr
        })
    }
}

pub fn managed() -> bool {
    nmcli(&["-t", "-f", "RUNNING", "general"]).is_ok_and(|out| out.trim() == "running")
}

pub fn read() -> Network {
    if !managed() {
        return Network::default();
    }
    let devices = nmcli(&["-t", "-f", "DEVICE,TYPE,STATE,CONNECTION", "device"])
        .map(|out| parse_devices(&out))
        .unwrap_or_default();
    let addresses = nmcli(&[
        "-t",
        "-f",
        "GENERAL.DEVICE,IP4.ADDRESS,IP6.ADDRESS",
        "device",
        "show",
    ])
    .map(|out| parse_addresses(&out))
    .unwrap_or_default();
    let enabled = nmcli(&["-t", "-f", "WIFI", "radio"]).is_ok_and(|out| out.trim() == "enabled");
    let known: Vec<String> = known_wifi().into_iter().map(|(_, ssid)| ssid).collect();
    let present = devices.iter().any(|d| d.kind == "wifi");
    let networks = if present && enabled {
        nmcli(&[
            "-t",
            "-f",
            "IN-USE,SSID,SIGNAL,SECURITY",
            "device",
            "wifi",
            "list",
            "--rescan",
            "no",
        ])
        .map(|out| parse_networks(&out, &known))
        .unwrap_or_default()
    } else {
        Vec::new()
    };
    assemble(devices, addresses, networks, present, enabled)
}

fn assemble(
    devices: Vec<Device>,
    addresses: HashMap<String, String>,
    networks: Vec<WifiNetwork>,
    present: bool,
    enabled: bool,
) -> Network {
    let active = |kind: &str| devices.iter().find(|d| d.kind == kind && d.connected());
    let connection = active("ethernet")
        .map(|d| Connection {
            kind: "ethernet",
            name: d.connection.clone(),
            address: addresses.get(&d.name).cloned(),
        })
        .or_else(|| {
            active("wifi").map(|d| Connection {
                kind: "wifi",
                name: networks
                    .iter()
                    .find(|n| n.connected)
                    .map_or_else(|| d.connection.clone(), |n| n.ssid.clone()),
                address: addresses.get(&d.name).cloned(),
            })
        });
    let wired = devices
        .iter()
        .filter(|d| d.kind == "ethernet" && d.state != "unmanaged")
        .map(|d| Wired {
            device: d.name.clone(),
            connected: d.connected(),
            address: addresses.get(&d.name).cloned(),
        })
        .collect();
    Network {
        managed: true,
        wifi: Wifi { present, enabled },
        connection,
        wired,
        networks,
    }
}

pub fn set_wifi(enabled: bool) -> Result<(), Failure> {
    ensure_managed()?;
    nmcli(&["radio", "wifi", if enabled { "on" } else { "off" }])
        .map(drop)
        .map_err(Failure::Other)
}

pub fn check_join(join: &Join) -> Result<(), Failure> {
    check_ssid(&join.ssid)?;
    if join
        .password
        .as_deref()
        .is_some_and(|password| !(8..=63).contains(&password.len()) || password.contains('\0'))
    {
        return Err(Failure::InvalidPassword);
    }
    Ok(())
}

pub fn check_ssid(ssid: &str) -> Result<(), Failure> {
    if (1..=32).contains(&ssid.len()) && !ssid.contains('\0') {
        Ok(())
    } else {
        Err(Failure::InvalidSsid)
    }
}

pub fn join(join: &Join) -> Result<(), Failure> {
    ensure_managed()?;
    let known = known_wifi()
        .into_iter()
        .find(|(_, ssid)| *ssid == join.ssid)
        .map(|(uuid, _)| uuid);
    let result = match (&known, join.password.as_deref()) {
        (Some(uuid), Some(password)) => nmcli(&[
            "connection",
            "modify",
            uuid,
            "802-11-wireless-security.psk",
            password,
        ])
        .and_then(|_| nmcli(&["--wait", "45", "connection", "up", uuid])),
        (Some(uuid), None) => nmcli(&["--wait", "45", "connection", "up", uuid]),
        (None, Some(password)) => nmcli(&[
            "--wait", "45", "device", "wifi", "connect", &join.ssid, "password", password,
        ]),
        (None, None) => nmcli(&["--wait", "45", "device", "wifi", "connect", &join.ssid]),
    };
    result.map(drop).map_err(|why| classify(&why))
}

pub fn forget(ssid: &str) -> Result<(), Failure> {
    ensure_managed()?;
    for (uuid, _) in known_wifi().into_iter().filter(|(_, known)| known == ssid) {
        nmcli(&["connection", "delete", &uuid]).map_err(Failure::Other)?;
    }
    Ok(())
}

pub fn scan() -> Result<(), Failure> {
    ensure_managed()?;
    match nmcli(&["device", "wifi", "rescan"]) {
        Err(why) if !why.to_ascii_lowercase().contains("not allowed") => Err(Failure::Other(why)),
        _ => Ok(()),
    }
}

fn ensure_managed() -> Result<(), Failure> {
    if managed() {
        Ok(())
    } else {
        Err(Failure::Unmanaged)
    }
}

fn classify(error: &str) -> Failure {
    let error = error.to_ascii_lowercase();
    if ["secrets", "psk", "password", "authentication"]
        .iter()
        .any(|hint| error.contains(hint))
    {
        Failure::WrongPassword
    } else {
        Failure::ConnectFailed
    }
}

fn known_wifi() -> Vec<(String, String)> {
    let uuids: Vec<String> = nmcli(&["-t", "-f", "UUID,TYPE", "connection", "show"])
        .map(|out| {
            out.lines()
                .map(fields)
                .filter(|f| f.len() == 2 && f[1] == "802-11-wireless")
                .map(|mut f| f.swap_remove(0))
                .collect()
        })
        .unwrap_or_default();
    if uuids.is_empty() {
        return Vec::new();
    }
    let mut args = vec![
        "-t",
        "-f",
        "connection.uuid,802-11-wireless.ssid",
        "connection",
        "show",
    ];
    args.extend(uuids.iter().map(String::as_str));
    nmcli(&args)
        .map(|out| parse_known(&out))
        .unwrap_or_default()
}

fn fields(line: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(next) = chars.next() {
                    out.last_mut().unwrap().push(next);
                }
            }
            ':' => out.push(String::new()),
            c => out.last_mut().unwrap().push(c),
        }
    }
    out
}

fn pair(line: &str) -> Option<(&str, String)> {
    let (key, value) = line.split_once(':')?;
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    Some((key, out))
}

fn parse_devices(text: &str) -> Vec<Device> {
    text.lines()
        .map(fields)
        .filter(|f| f.len() == 4)
        .map(|f| {
            let mut f = f.into_iter();
            Device {
                name: f.next().unwrap_or_default(),
                kind: f.next().unwrap_or_default(),
                state: f.next().unwrap_or_default(),
                connection: f.next().unwrap_or_default(),
            }
        })
        .collect()
}

fn parse_addresses(text: &str) -> HashMap<String, String> {
    let mut found: HashMap<String, (Option<String>, Option<String>)> = HashMap::new();
    let mut device = None;
    for line in text.lines() {
        let Some((key, value)) = pair(line) else {
            continue;
        };
        let address = || value.split('/').next().unwrap_or_default().to_owned();
        if key == "GENERAL.DEVICE" {
            device = Some(value.clone());
        } else if let Some(device) = &device {
            let entry = found.entry(device.clone()).or_default();
            if key.starts_with("IP4.ADDRESS") && entry.0.is_none() && !value.is_empty() {
                entry.0 = Some(address());
            } else if key.starts_with("IP6.ADDRESS")
                && entry.1.is_none()
                && !value.is_empty()
                && !value.to_ascii_lowercase().starts_with("fe80")
            {
                entry.1 = Some(address());
            }
        }
    }
    found
        .into_iter()
        .filter_map(|(device, (v4, v6))| v4.or(v6).map(|address| (device, address)))
        .collect()
}

fn parse_known(text: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let mut uuid = None;
    for line in text.lines() {
        match pair(line) {
            Some(("connection.uuid", value)) => uuid = Some(value),
            Some(("802-11-wireless.ssid", ssid)) => {
                if let Some(uuid) = uuid.take()
                    && !ssid.is_empty()
                {
                    found.push((uuid, ssid));
                }
            }
            _ => {}
        }
    }
    found
}

fn parse_networks(text: &str, known: &[String]) -> Vec<WifiNetwork> {
    let mut best: HashMap<String, WifiNetwork> = HashMap::new();
    for f in text.lines().map(fields).filter(|f| f.len() == 4) {
        let ssid = f[1].clone();
        if ssid.is_empty() {
            continue;
        }
        let security = f[3].trim();
        let network = WifiNetwork {
            signal: f[2].trim().parse::<u8>().unwrap_or(0).min(100),
            secure: !security.is_empty() && security != "--",
            connected: f[0].trim() == "*",
            known: known.contains(&ssid),
            ssid,
        };
        match best.get_mut(&network.ssid) {
            Some(existing) => {
                let connected = existing.connected || network.connected;
                if network.signal > existing.signal {
                    *existing = network;
                }
                existing.connected = connected;
            }
            None => {
                best.insert(network.ssid.clone(), network);
            }
        }
    }
    let mut networks: Vec<WifiNetwork> = best.into_values().collect();
    networks.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then(b.signal.cmp(&a.signal))
            .then_with(|| a.ssid.cmp(&b.ssid))
    });
    networks
}

pub fn routes(server: Arc<Server>) -> Router {
    Router::new()
        .route("/network", get(network_view))
        .route("/network/wifi", put(network_wifi))
        .route("/network/wifi/connect", post(network_join))
        .route("/network/wifi/forget", post(network_forget))
        .route("/network/wifi/scan", post(network_scan))
        .with_state(server)
}

fn network_error(why: Failure) -> AppError {
    match why {
        Failure::Other(detail) => AppError::internal(detail),
        Failure::Unmanaged => AppError::Api(StatusCode::CONFLICT, why.code()),
        _ => AppError::Api(StatusCode::BAD_REQUEST, why.code()),
    }
}

async fn network_blocking(
    work: impl FnOnce() -> std::result::Result<(), Failure> + Send + 'static,
) -> Answer<StatusCode> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(AppError::internal)?
        .map_err(network_error)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn network_view(_: SignedIn) -> Answer<Json<Network>> {
    tokio::task::spawn_blocking(|| Json(read()))
        .await
        .map_err(AppError::internal)
}

async fn network_wifi(
    seat: Option<Extension<Seat>>,
    Person(user): Person,
    Json(body): Json<Toggle>,
) -> Answer<StatusCode> {
    innos::api::at_desk_or_admin(&seat, &user)?;
    network_blocking(move || set_wifi(body.enabled)).await
}

async fn network_join(
    seat: Option<Extension<Seat>>,
    Person(user): Person,
    Json(body): Json<Join>,
) -> Answer<StatusCode> {
    innos::api::at_desk_or_admin(&seat, &user)?;
    check_join(&body).map_err(network_error)?;
    network_blocking(move || join(&body)).await
}

async fn network_forget(
    seat: Option<Extension<Seat>>,
    Person(user): Person,
    Json(body): Json<Forget>,
) -> Answer<StatusCode> {
    innos::api::at_desk_or_admin(&seat, &user)?;
    check_ssid(&body.ssid).map_err(network_error)?;
    network_blocking(move || forget(&body.ssid)).await
}

async fn network_scan(_: Person) -> Answer<StatusCode> {
    network_blocking(scan).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terse_fields_unescape_colons_and_backslashes() {
        assert_eq!(
            fields(r"*:Cafe\: Free:80:WPA2"),
            ["*", "Cafe: Free", "80", "WPA2"]
        );
        assert_eq!(fields(r" :back\\slash:5:"), [" ", r"back\slash", "5", ""]);
    }

    #[test]
    fn wifi_list_is_deduped_sorted_and_hides_hidden_networks() {
        let out = "\
 :Neighbour:90:WPA2
 :Home\\:5G:40:WPA2 WPA3
*:Home\\:5G:35:WPA2 WPA3
 ::70:WPA2
 :Neighbour:60:WPA2
 :Open Cafe:50:
";
        let networks = parse_networks(out, &["Home:5G".to_owned()]);
        assert_eq!(
            networks,
            vec![
                WifiNetwork {
                    ssid: "Home:5G".into(),
                    signal: 40,
                    secure: true,
                    connected: true,
                    known: true,
                },
                WifiNetwork {
                    ssid: "Neighbour".into(),
                    signal: 90,
                    secure: true,
                    connected: false,
                    known: false,
                },
                WifiNetwork {
                    ssid: "Open Cafe".into(),
                    signal: 50,
                    secure: false,
                    connected: false,
                    known: false,
                },
            ]
        );
    }

    #[test]
    fn devices_and_addresses_build_the_connection() {
        let devices = parse_devices(
            "\
wlp2s0:wifi:connected:Home\\:5G
enp3s0:ethernet:unavailable:
veth12:ethernet:unmanaged:
lo:loopback:connected (externally):lo
",
        );
        assert_eq!(devices.len(), 4);
        assert_eq!(devices[0].connection, "Home:5G");
        let addresses = parse_addresses(
            "\
GENERAL.DEVICE:wlp2s0
IP4.ADDRESS[1]:192.168.1.20/24
IP6.ADDRESS[1]:fe80\\:\\:1/64

GENERAL.DEVICE:enp3s0

GENERAL.DEVICE:lo
IP4.ADDRESS[1]:127.0.0.1/8
IP6.ADDRESS[1]:\\:\\:1/128
",
        );
        assert_eq!(
            addresses.get("wlp2s0").map(String::as_str),
            Some("192.168.1.20")
        );
        assert_eq!(addresses.get("enp3s0"), None);
        let network = assemble(devices, addresses, Vec::new(), true, true);
        assert_eq!(
            network.connection,
            Some(Connection {
                kind: "wifi",
                name: "Home:5G".into(),
                address: Some("192.168.1.20".into()),
            })
        );
        assert_eq!(
            network.wired,
            vec![Wired {
                device: "enp3s0".into(),
                connected: false,
                address: None,
            }]
        );
    }

    #[test]
    fn ethernet_wins_over_wifi_and_v6_is_a_fallback() {
        let devices = parse_devices(
            "enp3s0:ethernet:connected:Wired connection 1\nwlp2s0:wifi:connected:Home\n",
        );
        let addresses = parse_addresses(
            "GENERAL.DEVICE:enp3s0\nIP6.ADDRESS[1]:fe80::2/64\nIP6.ADDRESS[2]:2001:db8::5/64\n",
        );
        let network = assemble(devices, addresses, Vec::new(), true, true);
        let connection = network.connection.unwrap();
        assert_eq!(connection.kind, "ethernet");
        assert_eq!(connection.address.as_deref(), Some("2001:db8::5"));
    }

    #[test]
    fn known_profiles_pair_uuids_with_ssids() {
        let out = "\
connection.uuid:1111
802-11-wireless.ssid:Home\\:5G

connection.uuid:2222
802-11-wireless.ssid:Office
";
        assert_eq!(
            parse_known(out),
            vec![
                ("1111".to_owned(), "Home:5G".to_owned()),
                ("2222".to_owned(), "Office".to_owned())
            ]
        );
    }

    #[test]
    fn auth_failures_are_wrong_passwords() {
        assert_eq!(
            classify(
                "Error: Connection activation failed: Secrets were required, but not provided."
            ),
            Failure::WrongPassword
        );
        assert_eq!(
            classify("Error: No network with SSID 'Nope' found."),
            Failure::ConnectFailed
        );
    }

    #[test]
    fn ssid_and_password_lengths_are_checked() {
        let join = |ssid: &str, password: Option<&str>| Join {
            ssid: ssid.into(),
            password: password.map(Into::into),
        };
        assert!(check_join(&join("Home", Some("hunter22"))).is_ok());
        assert!(check_join(&join("Home", None)).is_ok());
        assert_eq!(check_join(&join("", None)), Err(Failure::InvalidSsid));
        assert_eq!(
            check_join(&join(&"a".repeat(33), None)),
            Err(Failure::InvalidSsid)
        );
        assert_eq!(
            check_join(&join("Home", Some("short"))),
            Err(Failure::InvalidPassword)
        );
        assert_eq!(
            check_join(&join("Home", Some(&"a".repeat(64)))),
            Err(Failure::InvalidPassword)
        );
    }
}
