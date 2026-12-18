use std::{fs, path::Path, sync::Arc};

use axum::{
    Extension, Json, Router,
    http::StatusCode,
    routing::get,
};
use innos::{
    api::{Person, Server, SignedIn},
    error::{AppError, Result as Answer},
    seats::Seat,
};

use serde::{Deserialize, Serialize};

const SUPPLIES: &str = "/sys/class/power_supply";

#[derive(Serialize, Default, Debug, PartialEq)]
pub struct Power {
    pub batteries: Vec<Battery>,
    pub on_ac: Option<bool>,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct Battery {
    pub name: String,
    pub percent: u8,
    pub state: &'static str,
    pub seconds_left: Option<u64>,
}

#[derive(Deserialize)]
pub struct Action {
    pub action: String,
}

pub fn read() -> Power {
    read_from(Path::new(SUPPLIES))
}

fn read_from(root: &Path) -> Power {
    let mut power = Power::default();
    let Ok(entries) = fs::read_dir(root) else {
        return power;
    };
    let mut names: Vec<String> = entries
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    for name in names {
        let dir = root.join(&name);
        let value = |file: &str| {
            fs::read_to_string(dir.join(file))
                .ok()
                .map(|v| v.trim().to_owned())
        };
        let number = |file: &str| value(file).and_then(|v| v.parse::<i64>().ok());
        match value("type").as_deref() {
            Some("Mains" | "USB") => {
                let online = number("online") == Some(1);
                power.on_ac = Some(power.on_ac.unwrap_or(false) || online);
            }
            Some("Battery") => {
                if value("scope").as_deref() == Some("Device") || number("present") == Some(0) {
                    continue;
                }
                let state = match value("status").as_deref() {
                    Some("Charging") => "charging",
                    Some("Discharging") => "discharging",
                    Some("Full") => "full",
                    Some("Not charging") => "not_charging",
                    _ => "unknown",
                };
                let (now, full, rate) = match number("energy_now") {
                    Some(now) => (Some(now), number("energy_full"), number("power_now")),
                    None => (
                        number("charge_now"),
                        number("charge_full"),
                        number("current_now"),
                    ),
                };
                let percent = number("capacity")
                    .or_else(|| match (now, full) {
                        (Some(now), Some(full)) if full > 0 => Some(now * 100 / full),
                        _ => None,
                    })
                    .unwrap_or(0)
                    .clamp(0, 100) as u8;
                let rate = rate.map(i64::abs).filter(|rate| *rate > 0);
                let remaining = match state {
                    "discharging" => now,
                    "charging" => now.zip(full).map(|(now, full)| full - now),
                    _ => None,
                };
                let seconds_left = remaining
                    .zip(rate)
                    .map(|(left, rate)| (left.max(0) as u64) * 3600 / rate as u64)
                    .filter(|seconds| *seconds > 0);
                power.batteries.push(Battery {
                    name,
                    percent,
                    state,
                    seconds_left,
                });
            }
            _ => {}
        }
    }
    power
}

pub fn command(action: &str) -> Option<&'static str> {
    match action {
        "sleep" => Some("suspend"),
        "restart" => Some("reboot"),
        "shut_down" => Some("poweroff"),
        _ => None,
    }
}

pub fn routes(server: Arc<Server>) -> Router {
    Router::new()
        .route("/power", get(power_view).post(power_action))
        .with_state(server)
}

async fn power_view(_: SignedIn) -> Answer<Json<Power>> {
    tokio::task::spawn_blocking(|| Json(read()))
        .await
        .map_err(AppError::internal)
}

async fn power_action(
    seat: Option<Extension<Seat>>,
    Person(user): Person,
    Json(body): Json<Action>,
) -> Answer<StatusCode> {
    innos::api::at_desk_or_admin(&seat, &user)?;
    let verb = command(&body.action)
        .ok_or(AppError::Api(StatusCode::BAD_REQUEST, "invalid_action"))?;
    if !innos::power::managed() {
        return Err(AppError::Api(StatusCode::CONFLICT, "unmanaged"));
    }
    tokio::task::spawn_blocking(move || innos::power::act(verb))
        .await
        .map_err(AppError::internal)?
        .map_err(AppError::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn supply(root: &Path, name: &str, files: &[(&str, &str)]) {
        let dir = root.join(name);
        fs::create_dir_all(&dir).unwrap();
        for (file, value) in files {
            fs::write(dir.join(file), format!("{value}\n")).unwrap();
        }
    }

    #[test]
    fn batteries_and_mains_are_read_from_sysfs() {
        let root =
            std::env::temp_dir().join(format!("innos-power-{}", uuid::Uuid::new_v4().simple()));
        supply(&root, "AC", &[("type", "Mains"), ("online", "0")]);
        supply(
            &root,
            "BAT0",
            &[
                ("type", "Battery"),
                ("status", "Discharging"),
                ("capacity", "57"),
                ("energy_now", "30000000"),
                ("energy_full", "52000000"),
                ("power_now", "10000000"),
            ],
        );
        supply(
            &root,
            "BAT1",
            &[
                ("type", "Battery"),
                ("status", "Charging"),
                ("charge_now", "1000000"),
                ("charge_full", "4000000"),
                ("current_now", "-1500000"),
            ],
        );
        supply(
            &root,
            "BAT2",
            &[
                ("type", "Battery"),
                ("status", "Not charging"),
                ("capacity", "80"),
                ("power_now", "0"),
            ],
        );
        supply(
            &root,
            "hidpp_battery_0",
            &[("type", "Battery"), ("scope", "Device"), ("capacity", "20")],
        );
        let power = read_from(&root);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(power.on_ac, Some(false));
        assert_eq!(
            power.batteries,
            vec![
                Battery {
                    name: "BAT0".into(),
                    percent: 57,
                    state: "discharging",
                    seconds_left: Some(10800),
                },
                Battery {
                    name: "BAT1".into(),
                    percent: 25,
                    state: "charging",
                    seconds_left: Some(7200),
                },
                Battery {
                    name: "BAT2".into(),
                    percent: 80,
                    state: "not_charging",
                    seconds_left: None,
                },
            ]
        );
    }

    #[test]
    fn machines_without_supplies_report_nothing() {
        let power = read_from(Path::new("/nonexistent/power_supply"));
        assert_eq!(power, Power::default());
    }

    #[test]
    fn only_known_actions_map_to_systemctl() {
        assert_eq!(command("sleep"), Some("suspend"));
        assert_eq!(command("restart"), Some("reboot"));
        assert_eq!(command("shut_down"), Some("poweroff"));
        assert_eq!(command("hibernate"), None);
    }
}
