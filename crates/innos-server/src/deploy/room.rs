use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use super::container::size;

const GB: u64 = 1 << 30;
const MB: u64 = 1 << 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Room {
    pub memory: u64,
    pub millis: u64,
    #[serde(default)]
    pub gpus: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Needs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub millis: Option<u64>,
}

/// Who gets the room when there isn't enough for everyone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    Low,
    #[default]
    Normal,
    High,
}

impl Priority {
    pub fn check(raw: Option<&str>, problem: &mut impl FnMut(&str)) -> Self {
        match raw {
            None => Self::Normal,
            Some("low") => Self::Low,
            Some("high") => Self::High,
            Some(_) => {
                problem("Set priority to \"high\" or \"low\", or leave it out.");
                Self::Normal
            }
        }
    }

    pub fn is_normal(&self) -> bool {
        *self == Self::Normal
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawNeeds {
    memory: Option<toml::Value>,
    cpus: Option<toml::Value>,
}

impl RawNeeds {
    pub fn check(
        self,
        memory_limit: Option<u64>,
        cpu_limit: Option<f64>,
        problem: &mut impl FnMut(&str),
    ) -> Needs {
        let memory = self.memory.and_then(|value| {
            let found = size(&value).filter(|bytes| *bytes > 0);
            if found.is_none() {
                problem("Set needs.memory to a size like \"512m\".");
            }
            found
        });
        let cpus = self.cpus.and_then(|value| {
            let found = value
                .as_float()
                .or(value.as_integer().map(|n| n as f64))
                .filter(|cpus| (0.001..=512.0).contains(cpus));
            if found.is_none() {
                problem("Set needs.cpus to a number like 0.25 or 2.");
            }
            found
        });
        if let (Some(needs), Some(limit)) = (memory, memory_limit)
            && needs > limit
        {
            problem("It can't need more memory than its memory limit.");
        }
        if let (Some(needs), Some(limit)) = (cpus, cpu_limit)
            && needs > limit
        {
            problem("It can't need more cpus than its cpus limit.");
        }
        Needs {
            memory,
            millis: cpus.map(millis),
        }
    }
}

pub fn millis(cpus: f64) -> u64 {
    (cpus * 1000.0).round() as u64
}

impl Needs {
    pub fn or(self, memory: Option<u64>, cpus: Option<f64>) -> Room {
        Room {
            memory: self.memory.or(memory).unwrap_or(0),
            millis: self.millis.or(cpus.map(millis)).unwrap_or(0),
            gpus: 0,
        }
    }
}

impl Room {
    pub fn usable(memory: u64, cores: u64) -> Self {
        let first = memory.min(2 * GB);
        let kept = first / 4 + (memory - first) / 20;
        Self {
            memory: memory - kept,
            millis: cores * 950,
            gpus: 0,
        }
    }

    pub fn here() -> Self {
        static HERE: OnceLock<Room> = OnceLock::new();
        let room = *HERE.get_or_init(|| {
            let mut system = sysinfo::System::new();
            system.refresh_memory();
            let cores = std::thread::available_parallelism().map_or(1, usize::from);
            Self::usable(system.total_memory(), cores as u64)
        });
        Self { gpus: crate::services::gpus::here(), ..room }
    }

    pub fn is_nothing(self) -> bool {
        self == Self::default()
    }

    pub fn times(self, copies: usize) -> Self {
        let copies = copies as u64;
        Self {
            memory: self.memory.saturating_mul(copies),
            millis: self.millis.saturating_mul(copies),
            gpus: self.gpus.saturating_mul(copies),
        }
    }

    pub fn plus(self, other: Self) -> Self {
        Self {
            memory: self.memory.saturating_add(other.memory),
            millis: self.millis.saturating_add(other.millis),
            gpus: self.gpus.saturating_add(other.gpus),
        }
    }

    pub fn minus(self, other: Self) -> Self {
        Self {
            memory: self.memory.saturating_sub(other.memory),
            millis: self.millis.saturating_sub(other.millis),
            gpus: self.gpus.saturating_sub(other.gpus),
        }
    }

    pub fn holds(self, needs: Self) -> usize {
        let fit = |have: u64, each: u64| have.checked_div(each).unwrap_or(u64::MAX);
        let copies = fit(self.memory, needs.memory)
            .min(fit(self.millis, needs.millis))
            .min(fit(self.gpus, needs.gpus));
        usize::try_from(copies).unwrap_or(usize::MAX)
    }

    pub fn share_of(self, total: Self) -> u64 {
        let share = |used: u64, total: u64| match total {
            0 => 1000,
            total => (u128::from(used) * 1000 / u128::from(total)) as u64,
        };
        share(self.memory, total.memory).max(share(self.millis, total.millis))
    }
}

pub fn memory_text(bytes: u64) -> String {
    if bytes < GB {
        return format!("{} MB", bytes / MB);
    }
    let tenths = bytes * 10 / GB;
    match tenths % 10 {
        0 => format!("{} GB", tenths / 10),
        rest => format!("{}.{rest} GB", tenths / 10),
    }
}

pub fn cores_text(millis: u64) -> String {
    let cores = millis as f64 / 1000.0;
    match millis {
        1000 => "1 core".into(),
        _ => format!("{cores} cores"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room(memory: u64, millis: u64) -> Room {
        Room { memory, millis, gpus: 0 }
    }

    #[test]
    fn holds_some_back_for_the_system() {
        assert_eq!(Room::usable(GB, 2).memory, 768 * MB);
        assert_eq!(Room::usable(2 * GB, 1), room(1536 * MB, 950));
        let big = Room::usable(64 * GB, 16);
        assert!(big.memory > 60 * GB && big.memory < 61 * GB);
    }

    #[test]
    fn counts_how_many_copies_fit() {
        let total = room(4 * GB, 2000);
        assert_eq!(total.holds(room(GB, 0)), 4);
        assert_eq!(total.holds(room(GB, 1500)), 1);
        assert_eq!(total.holds(room(5 * GB, 0)), 0);
        assert_eq!(total.holds(Room::default()), usize::MAX);
        assert_eq!(room(GB, 1000).share_of(total), 500);
        let needs = Room { gpus: 2, ..room(GB, 0) };
        assert_eq!(total.holds(needs), 0);
        assert_eq!(Room { gpus: 5, ..total }.holds(needs), 2);
    }

    #[test]
    fn says_sizes_plainly() {
        assert_eq!(memory_text(2 * GB), "2 GB");
        assert_eq!(memory_text(GB + GB / 4), "1.2 GB");
        assert_eq!(memory_text(512 * MB), "512 MB");
        assert_eq!(cores_text(1000), "1 core");
        assert_eq!(cores_text(250), "0.25 cores");
    }
}
