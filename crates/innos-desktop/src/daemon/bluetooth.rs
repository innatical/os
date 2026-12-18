use std::{
    io::ErrorKind,
    process::{Command, Stdio},
    sync::{Arc, mpsc},
    time::Duration,
};

use axum::{
    Extension, Json, Router,
    http::StatusCode,
    routing::{get, post},
};
use innos::{
    api::{Person, Server, SignedIn},
    error::{AppError, Result as Answer},
    seats::Seat,
    store::User,
};
use serde::{Deserialize, Serialize};

const QUICK: Duration = Duration::from_secs(5);
const SLOW: Duration = Duration::from_secs(40);
const SCAN_SECONDS: &str = "8";

#[derive(Serialize, Default, Debug, PartialEq)]
pub struct Bluetooth {
    pub available: bool,
    pub powered: bool,
    pub devices: Vec<Device>,
}

#[derive(Serialize, Debug, PartialEq, Clone)]
pub struct Device {
    pub address: String,
    pub name: String,
    pub kind: String,
    pub paired: bool,
    pub connected: bool,
}

#[derive(Deserialize)]
pub struct Toggle {
    pub enabled: bool,
}

#[derive(Deserialize)]
pub struct Target {
    pub address: String,
}

#[derive(Debug, PartialEq)]
pub enum Failure {
    Unavailable,
    InvalidDevice,
    Off,
    PairFailed,
    ConnectFailed,
    Other(String),
}

impl Failure {
    pub fn code(&self) -> &'static str {
        match self {
            Failure::Unavailable => "bluetooth_unavailable",
            Failure::InvalidDevice => "invalid_device",
            Failure::Off => "bluetooth_off",
            Failure::PairFailed => "pair_failed",
            Failure::ConnectFailed => "device_connect_failed",
            Failure::Other(_) => "bluetooth_failed",
        }
    }
}

fn bluetoothctl(args: &[&str], wait: Duration) -> Result<String, Failure> {
    let child = Command::new("bluetoothctl")
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let child = match child {
        Ok(child) => child,
        Err(e) if e.kind() == ErrorKind::NotFound => return Err(Failure::Unavailable),
        Err(e) => return Err(Failure::Other(format!("couldn't run bluetoothctl: {e}"))),
    };
    let pid = child.id() as libc::pid_t;
    let (done, finished) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        if finished.recv_timeout(wait) == Err(mpsc::RecvTimeoutError::Timeout) {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    });
    let output = child.wait_with_output();
    let _ = done.send(());
    let output = output.map_err(|e| Failure::Other(format!("bluetoothctl: {e}")))?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    if text.contains("No default controller available") || text.contains("Waiting to connect to bluetoothd") {
        return Err(Failure::Unavailable);
    }
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(Failure::Other(if error.is_empty() { text.trim().to_owned() } else { error }));
    }
    Ok(text)
}

fn field<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    text.lines().find_map(|line| line.trim().strip_prefix(name)?.strip_prefix(':').map(str::trim))
}

fn yes(text: &str, name: &str) -> bool {
    field(text, name) == Some("yes")
}

pub fn valid_address(address: &str) -> bool {
    address.len() == 17
        && address.split(':').count() == 6
        && address.split(':').all(|part| part.len() == 2 && part.chars().all(|c| c.is_ascii_hexdigit()))
}

fn addresses(list: &str) -> Vec<String> {
    list.lines()
        .filter_map(|line| line.trim().strip_prefix("Device ")?.split_whitespace().next())
        .filter(|address| valid_address(address))
        .map(str::to_owned)
        .collect()
}

fn device(address: &str, info: &str) -> Option<Device> {
    let name = field(info, "Name").or_else(|| field(info, "Alias"))?;
    let unnamed = name.replace('-', ":").eq_ignore_ascii_case(address);
    let paired = yes(info, "Paired");
    if unnamed && !paired {
        return None;
    }
    Some(Device {
        address: address.to_owned(),
        name: name.to_owned(),
        kind: field(info, "Icon").unwrap_or_default().to_owned(),
        paired,
        connected: yes(info, "Connected"),
    })
}

pub fn read() -> Bluetooth {
    let Ok(shown) = bluetoothctl(&["show"], QUICK) else {
        return Bluetooth::default();
    };
    let powered = yes(&shown, "Powered");
    let mut devices: Vec<Device> = bluetoothctl(&["devices"], QUICK)
        .map(|list| addresses(&list))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|address| {
            let info = bluetoothctl(&["info", &address], QUICK).ok()?;
            device(&address, &info)
        })
        .collect();
    devices.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then(b.paired.cmp(&a.paired))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Bluetooth { available: true, powered, devices }
}

fn checked(address: &str) -> Result<(), Failure> {
    if valid_address(address) { Ok(()) } else { Err(Failure::InvalidDevice) }
}

fn powered() -> Result<(), Failure> {
    let shown = bluetoothctl(&["show"], QUICK)?;
    if yes(&shown, "Powered") { Ok(()) } else { Err(Failure::Off) }
}

pub fn set_powered(on: bool) -> Result<(), Failure> {
    bluetoothctl(&["power", if on { "on" } else { "off" }], QUICK).map(drop)
}

pub fn scan() -> Result<(), Failure> {
    powered()?;
    bluetoothctl(&["--timeout", SCAN_SECONDS, "scan", "on"], SLOW).map(drop)
}

pub fn pair(address: &str) -> Result<(), Failure> {
    checked(address)?;
    powered()?;
    let paired = bluetoothctl(&["--agent", "NoInputNoOutput", "pair", address], SLOW)
        .map_err(|_| Failure::PairFailed)?;
    if !(paired.contains("Pairing successful") || paired.contains("AlreadyExists")) {
        return Err(Failure::PairFailed);
    }
    bluetoothctl(&["trust", address], QUICK)?;
    connect(address)
}

pub fn connect(address: &str) -> Result<(), Failure> {
    checked(address)?;
    powered()?;
    let output = bluetoothctl(&["connect", address], SLOW).map_err(|_| Failure::ConnectFailed)?;
    if output.contains("Connection successful") {
        Ok(())
    } else {
        Err(Failure::ConnectFailed)
    }
}

pub fn disconnect(address: &str) -> Result<(), Failure> {
    checked(address)?;
    bluetoothctl(&["disconnect", address], SLOW).map(drop)
}

pub fn forget(address: &str) -> Result<(), Failure> {
    checked(address)?;
    bluetoothctl(&["remove", address], QUICK).map(drop)
}


pub fn routes(server: Arc<Server>) -> Router {
    Router::new()
        .route("/bluetooth", get(bluetooth_view).put(bluetooth_power))
        .route("/bluetooth/scan", post(bluetooth_scan))
        .route("/bluetooth/pair", post(bluetooth_pair))
        .route("/bluetooth/connect", post(bluetooth_connect))
        .route("/bluetooth/disconnect", post(bluetooth_disconnect))
        .route("/bluetooth/forget", post(bluetooth_forget))
        .with_state(server)
}

fn bluetooth_error(why: Failure) -> AppError {
    match why {
        Failure::Other(detail) => AppError::internal(detail),
        Failure::Unavailable => AppError::Api(StatusCode::CONFLICT, why.code()),
        _ => AppError::Api(StatusCode::BAD_REQUEST, why.code()),
    }
}

async fn bluetooth_blocking(
    work: impl FnOnce() -> std::result::Result<(), Failure> + Send + 'static,
) -> Answer<StatusCode> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(AppError::internal)?
        .map_err(bluetooth_error)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn bluetooth_view(_: SignedIn) -> Answer<Json<Bluetooth>> {
    tokio::task::spawn_blocking(|| Json(read()))
        .await
        .map_err(AppError::internal)
}

async fn bluetooth_power(
    seat: Option<Extension<Seat>>,
    Person(user): Person,
    Json(body): Json<Toggle>,
) -> Answer<StatusCode> {
    innos::api::at_desk_or_admin(&seat, &user)?;
    bluetooth_blocking(move || set_powered(body.enabled)).await
}

async fn bluetooth_scan(seat: Option<Extension<Seat>>, Person(user): Person) -> Answer<StatusCode> {
    innos::api::at_desk_or_admin(&seat, &user)?;
    bluetooth_blocking(scan).await
}

async fn bluetooth_device(
    seat: Option<Extension<Seat>>,
    user: &User,
    target: Target,
    work: fn(&str) -> std::result::Result<(), Failure>,
) -> Answer<StatusCode> {
    innos::api::at_desk_or_admin(&seat, user)?;
    if !valid_address(&target.address) {
        return Err(bluetooth_error(Failure::InvalidDevice));
    }
    bluetooth_blocking(move || work(&target.address)).await
}

async fn bluetooth_pair(
    seat: Option<Extension<Seat>>,
    Person(user): Person,
    Json(body): Json<Target>,
) -> Answer<StatusCode> {
    bluetooth_device(seat, &user, body, pair).await
}

async fn bluetooth_connect(
    seat: Option<Extension<Seat>>,
    Person(user): Person,
    Json(body): Json<Target>,
) -> Answer<StatusCode> {
    bluetooth_device(seat, &user, body, connect).await
}

async fn bluetooth_disconnect(
    seat: Option<Extension<Seat>>,
    Person(user): Person,
    Json(body): Json<Target>,
) -> Answer<StatusCode> {
    bluetooth_device(seat, &user, body, disconnect).await
}

async fn bluetooth_forget(
    seat: Option<Extension<Seat>>,
    Person(user): Person,
    Json(body): Json<Target>,
) -> Answer<StatusCode> {
    bluetooth_device(seat, &user, body, forget).await
}

#[cfg(test)]
mod tests {
    use super::*;

    const INFO: &str = "Device 00:1B:66:AA:BB:CC (public)
\tName: WH-1000XM4
\tAlias: WH-1000XM4
\tClass: 0x00240404
\tIcon: audio-headset
\tPaired: yes
\tBonded: yes
\tTrusted: yes
\tBlocked: no
\tConnected: yes
";

    #[test]
    fn reads_a_device() {
        let found = device("00:1B:66:AA:BB:CC", INFO).unwrap();
        assert_eq!(found.name, "WH-1000XM4");
        assert_eq!(found.kind, "audio-headset");
        assert!(found.paired && found.connected);
    }

    #[test]
    fn skips_nearby_devices_without_a_name() {
        let info = "Device 4A:11:22:33:44:55 (random)\n\tAlias: 4A-11-22-33-44-55\n\tPaired: no\n\tConnected: no\n";
        assert_eq!(device("4A:11:22:33:44:55", info), None);
    }

    #[test]
    fn lists_addresses_and_checks_them() {
        let list = "Device 00:1B:66:AA:BB:CC WH-1000XM4\nDevice 4A:11:22:33:44:55 4A-11-22-33-44-55\nsomething else\n";
        assert_eq!(addresses(list), vec!["00:1B:66:AA:BB:CC", "4A:11:22:33:44:55"]);
        assert!(valid_address("00:1b:66:aa:bb:cc"));
        assert!(!valid_address("00:1B:66:AA:BB"));
        assert!(!valid_address("00:1B:66:AA:BB:CC; rm"));
    }
}
