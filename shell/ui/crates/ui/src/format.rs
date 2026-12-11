static CLOCK24: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_clock24(on: bool) {
    CLOCK24.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn time() -> &'static str {
    if CLOCK24.load(std::sync::atomic::Ordering::Relaxed) { "%H:%M" } else { "%-I:%M %p" }
}

pub fn time_seconds() -> &'static str {
    if CLOCK24.load(std::sync::atomic::Ordering::Relaxed) { "%H:%M:%S" } else { "%-I:%M:%S %p" }
}

const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];

pub fn bytes(value: f64) -> String {
    let (mut value, mut unit) = (value, 0);
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    let digits = if unit < 3 || value >= 100.0 { 0 } else { 1 };
    format!("{value:.digits$} {}", UNITS[unit])
}

pub fn rate(value: f64) -> String {
    format!("{}/s", bytes(value))
}

pub fn pct(value: f64) -> String {
    format!("{}%", value.round() as i64)
}

pub fn percent(used: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        used as f64 / total as f64 * 100.0
    }
}

pub fn uptime(seconds: u64) -> String {
    let days = seconds / 86400;
    let hours = (seconds % 86400) / 3600;
    if days > 0 {
        return format!("{days}d {hours}h");
    }
    let minutes = (seconds % 3600) / 60;
    if hours > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{minutes}m")
    }
}

fn zoned(ms: i64) -> Option<jiff::Zoned> {
    Some(
        jiff::Timestamp::from_millisecond(ms)
            .ok()?
            .to_zoned(jiff::tz::TimeZone::system()),
    )
}

pub fn when(ms: i64) -> String {
    let Some(at) = zoned(ms) else {
        return String::new();
    };
    let now = jiff::Zoned::now().with_time_zone(at.time_zone().clone());
    let time = at.strftime(time()).to_string();
    let days = (now.date() - at.date()).get_days();
    match days {
        0 => format!("Today at {time}"),
        1 => format!("Yesterday at {time}"),
        _ if at.year() == now.year() => format!("{} at {time}", at.strftime("%b %-d")),
        _ => format!("{} at {time}", at.strftime("%b %-d, %Y")),
    }
}

pub fn day(seconds: i64) -> String {
    zoned(seconds * 1000)
        .map(|at| at.strftime("%b %-d, %Y").to_string())
        .unwrap_or_default()
}

pub fn local_hour(utc_hour: u32) -> (String, u32) {
    let today = jiff::Zoned::now()
        .with_time_zone(jiff::tz::TimeZone::UTC)
        .date();
    let Ok(at) = today
        .at(utc_hour as i8, 0, 0, 0)
        .to_zoned(jiff::tz::TimeZone::UTC)
    else {
        return (String::new(), 0);
    };
    let local = at.with_time_zone(jiff::tz::TimeZone::system());
    (
        local.strftime(time()).to_string(),
        local.hour() as u32 * 60 + local.minute() as u32,
    )
}
