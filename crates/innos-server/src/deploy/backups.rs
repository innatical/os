use serde::Deserialize;

use crate::services::policy::{Keep, Policy};

const DAYS: [&str; 7] = [
    "monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday",
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawBackups {
    enabled: Option<bool>,
    every: Option<String>,
    days: Option<Vec<String>>,
    start: Option<u8>,
    hours: Option<u8>,
    keep: Option<RawKeep>,
    rewind: Option<String>,
    bucket: Option<RawBucket>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawBucket {
    enabled: Option<bool>,
    keep: Option<RawKeep>,
    rewind: Option<String>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawKeep {
    #[serde(default)]
    hourly: u16,
    #[serde(default)]
    daily: u16,
    #[serde(default)]
    weekly: u16,
    #[serde(default)]
    monthly: u16,
}

impl From<RawKeep> for Keep {
    fn from(raw: RawKeep) -> Self {
        Self {
            hourly: raw.hourly,
            daily: raw.daily,
            weekly: raw.weekly,
            monthly: raw.monthly,
        }
    }
}

fn every(text: &str) -> Option<u16> {
    Some(match text {
        "1h" => 1,
        "2h" => 2,
        "4h" => 4,
        "6h" => 6,
        "12h" => 12,
        "24h" | "1d" => 24,
        "7d" => 168,
        _ => return None,
    })
}

fn rewind(text: &str, most: u8) -> Option<u8> {
    let days = text.strip_suffix('d')?.parse().ok()?;
    (1..=most).contains(&days).then_some(days)
}

pub(super) fn policy(raw: RawBackups, problem: &mut impl FnMut(&str)) -> Policy {
    let mut policy = Policy {
        deployed: true,
        enabled: raw.enabled.unwrap_or(true),
        ..Policy::default()
    };
    if let Some(text) = raw.every {
        match every(&text) {
            Some(hours) => policy.every_hours = hours,
            None => problem("Set backups.every to 1h, 2h, 4h, 6h, 12h, 1d or 7d."),
        }
    }
    if let Some(days) = raw.days {
        policy.days = 0;
        for day in &days {
            match DAYS.iter().position(|name| name == day) {
                Some(at) => policy.days |= 1 << at,
                None => problem("List whole day names in backups.days, like [\"sunday\"]."),
            }
        }
        if days.is_empty() {
            problem("List at least one day in backups.days.");
        }
    }
    policy.start = raw.start.unwrap_or(policy.start);
    if policy.start > 23 {
        problem("Set backups.start to an hour in UTC, from 0 to 23.");
    }
    let all_day = policy.every_hours < 24;
    policy.hours = raw.hours.unwrap_or(if all_day { 24 } else { policy.hours });
    if !(1..=24).contains(&policy.hours) {
        problem("Set backups.hours to how long backups may start for, from 1 to 24.");
    }
    if let Some(keep) = raw.keep {
        policy.keep = keep.into();
        policy.offsite_keep = keep.into();
    }
    if let Some(text) = raw.rewind {
        match rewind(&text, 35) {
            Some(days) => {
                policy.rewind_days = days;
                policy.offsite_rewind_days = days;
            }
            None => problem("Set backups.rewind to a number of days from 1d to 35d."),
        }
    }
    if let Some(bucket) = raw.bucket {
        policy.offsite = bucket.enabled.unwrap_or(true);
        if let Some(keep) = bucket.keep {
            policy.offsite_keep = keep.into();
        }
        if let Some(text) = bucket.rewind {
            match rewind(&text, 90) {
                Some(days) => policy.offsite_rewind_days = days,
                None => problem("Set backups.bucket.rewind to a number of days from 1d to 90d."),
            }
        }
    }
    let kept = [policy.keep, policy.offsite_keep];
    if kept.iter().any(|k| k.hourly > 168 || k.daily > 366 || k.weekly > 520 || k.monthly > 240) {
        problem("Keep at most 168 hourly, 366 daily, 520 weekly and 240 monthly backups.");
    }
    if kept.iter().any(|k| k.hourly + k.daily + k.weekly + k.monthly == 0) {
        problem("Keep at least one backup.");
    }
    policy
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: u64 = 3600;

    fn read(text: &str) -> Policy {
        policy(toml::from_str(text).unwrap(), &mut |problem| panic!("{problem}"))
    }

    fn hours_due(policy: Policy) -> usize {
        (0..24u64)
            .filter(|hour| policy.due(Some((23 + hour) * HOUR), (24 + hour) * HOUR))
            .count()
    }

    #[test]
    fn hourly_backups_run_every_hour_of_the_day() {
        assert_eq!(hours_due(read("every = '1h'")), 24);
        assert_eq!(hours_due(read("every = '1h'\nstart = 9")), 24);
        assert_eq!(hours_due(read("every = '1h'\nhours = 5")), 5);
        assert_eq!(read("every = '1d'").hours, Policy::default().hours);
        assert_eq!(read("").hours, Policy::default().hours);
    }
}
