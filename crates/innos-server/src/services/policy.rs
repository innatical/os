use std::collections::HashSet;

use serde::{Deserialize, Serialize};

const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;
pub const EVERY: [u16; 7] = [1, 2, 4, 6, 12, 24, 168];

type Bucket = fn(u64) -> u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Keep {
    pub hourly: u16,
    pub daily: u16,
    pub weekly: u16,
    pub monthly: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Policy {
    pub enabled: bool,
    pub every_hours: u16,
    pub days: u8,
    pub start: u8,
    pub hours: u8,
    pub keep: Keep,
    pub rewind_days: u8,
    pub offsite: bool,
    pub offsite_keep: Keep,
    pub offsite_rewind_days: u8,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub deployed: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            enabled: true,
            every_hours: 24,
            days: 0x7f,
            start: 3,
            hours: 3,
            keep: Keep {
                hourly: 24,
                daily: 7,
                weekly: 4,
                monthly: 3,
            },
            rewind_days: 7,
            offsite: true,
            offsite_keep: Keep {
                hourly: 24,
                daily: 30,
                weekly: 12,
                monthly: 12,
            },
            offsite_rewind_days: 14,
            deployed: false,
        }
    }
}

impl Policy {
    pub fn valid(&self) -> bool {
        EVERY.contains(&self.every_hours)
            && self.days & 0x7f != 0
            && self.start < 24
            && (1..=24).contains(&self.hours)
            && (1..=35).contains(&self.rewind_days)
            && (1..=90).contains(&self.offsite_rewind_days)
            && [self.keep, self.offsite_keep]
                .iter()
                .all(|k| k.hourly <= 168 && k.daily <= 366 && k.weekly <= 520 && k.monthly <= 240)
            && self.keep.hourly + self.keep.daily + self.keep.weekly + self.keep.monthly > 0
    }

    /// Rewinding replays the log from the full backup before the chosen time, so the log has to reach back that much further.
    pub fn log_days(&self, rewind: u8) -> u8 {
        let chosen: Vec<u8> = (0..14).filter(|day| self.days & (1 << (day % 7)) != 0).collect();
        let apart = chosen.windows(2).map(|pair| pair[1] - pair[0]).max().unwrap_or(7);
        let every = self.every_hours.div_ceil(24) as u8;
        rewind.saturating_add(apart.max(every))
    }

    pub fn server_log_days(&self, in_bucket: bool) -> u8 {
        match in_bucket {
            true => self.rewind_days,
            false => self.log_days(self.rewind_days),
        }
    }

    pub fn open(&self, now: u64) -> bool {
        let into = (now / HOUR % 24 + 24 - u64::from(self.start)) % 24;
        if into >= u64::from(self.hours) {
            return false;
        }
        let opened = now - into * HOUR;
        let weekday = (opened / DAY + 3) % 7;
        self.days & (1 << weekday) != 0
    }

    pub fn due(&self, last: Option<u64>, now: u64) -> bool {
        if !self.enabled || !self.open(now) {
            return false;
        }
        let every = u64::from(self.every_hours) * HOUR;
        let slack = (every / 4).min(HOUR);
        last.is_none_or(|last| now.saturating_sub(last) + slack >= every)
    }
}

fn week(at: u64) -> u64 {
    (at / DAY + 3) / 7
}

fn month(at: u64) -> u64 {
    let days = (at / DAY) as i64 + 719_468;
    let era = days.div_euclid(146_097);
    let doe = days - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year * 12 + month) as u64
}

pub fn keep(times: &[u64], keep: Keep) -> HashSet<u64> {
    let mut sorted = times.to_vec();
    sorted.sort_unstable_by(|a, b| b.cmp(a));
    let mut kept: HashSet<u64> = sorted.first().copied().into_iter().collect();
    let tiers: [(u16, Bucket); 4] = [
        (keep.hourly, |at| at / HOUR),
        (keep.daily, |at| at / DAY),
        (keep.weekly, week),
        (keep.monthly, month),
    ];
    for (count, bucket) in tiers {
        let mut seen = HashSet::new();
        for &at in &sorted {
            if seen.len() >= usize::from(count) {
                break;
            }
            if seen.insert(bucket(at)) {
                kept.insert(at);
            }
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    const MONDAY: u64 = 4 * DAY;

    #[test]
    fn logs_reach_back_to_the_backup_before_the_window() {
        let daily = Policy::default();
        assert_eq!(daily.log_days(7), 8);
        assert_eq!(Policy { every_hours: 168, ..daily }.log_days(7), 14);
        assert_eq!(Policy { days: 1 << 6, ..daily }.log_days(7), 14);
        assert_eq!(Policy { days: 0b1001, ..daily }.log_days(7), 11);
        let weekly = Policy { every_hours: 168, rewind_days: 1, ..daily };
        assert_eq!(weekly.server_log_days(false), 8);
        assert_eq!(weekly.server_log_days(true), 1);
    }

    #[test]
    fn the_window_opens_on_chosen_days_and_hours() {
        let policy = Policy {
            days: 1,
            start: 22,
            hours: 4,
            ..Policy::default()
        };
        assert!(policy.open(MONDAY + 22 * HOUR));
        assert!(policy.open(MONDAY + DAY + HOUR));
        assert!(!policy.open(MONDAY + DAY + 2 * HOUR));
        assert!(!policy.open(MONDAY + DAY + 22 * HOUR));
        assert!(!policy.open(MONDAY + 21 * HOUR));
    }

    #[test]
    fn backs_up_once_per_interval_inside_the_window() {
        let daily = Policy::default();
        let at = |hour: u64| MONDAY + hour * HOUR + 120;
        assert!(daily.due(None, at(3)));
        assert!(!daily.due(Some(at(3)), at(4)));
        assert!(daily.due(Some(at(3)), at(27)));
        assert!(!daily.due(None, at(7)));
        let hourly = Policy {
            every_hours: 1,
            hours: 24,
            ..Policy::default()
        };
        assert!(!hourly.due(Some(at(5)), at(5) + 1200));
        assert!(hourly.due(Some(at(5)), at(6)));
        assert!(
            !Policy {
                enabled: false,
                ..daily
            }
            .due(None, at(3))
        );
    }

    #[test]
    fn keeps_the_newest_backup_of_each_hour_day_week_and_month() {
        let times: Vec<u64> = (0..24 * 90).map(|h| MONDAY + h * HOUR).collect();
        let kept = keep(
            &times,
            Keep {
                hourly: 6,
                daily: 7,
                weekly: 4,
                monthly: 2,
            },
        );
        let newest = *times.last().unwrap();
        assert!(kept.contains(&newest));
        for h in 0..6 {
            assert!(kept.contains(&(newest - h * HOUR)));
        }
        assert!(!kept.contains(&(newest - 6 * HOUR)));
        assert!(kept.contains(&(newest - 24 * HOUR)));
        assert!(!kept.contains(&(newest - 30 * HOUR)));
        assert!(kept.len() <= 6 + 7 + 4 + 2);
        assert!(kept.len() >= 12);
        let only_one = keep(
            &[5, 9],
            Keep {
                hourly: 0,
                daily: 0,
                weekly: 0,
                monthly: 0,
            },
        );
        assert_eq!(only_one, HashSet::from([9]));
    }
}
