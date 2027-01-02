use std::{path::Path, thread};

use serde::Serialize;
use sysinfo::{Disks, MINIMUM_CPU_UPDATE_INTERVAL, System};

#[derive(Serialize)]
pub struct Usage {
    used: u64,
    total: u64,
}

#[derive(Serialize)]
pub struct Info {
    version: &'static str,
    hostname: Option<String>,
    os: Option<String>,
    arch: &'static str,
    uptime: u64,
    cpu_cores: usize,
    cpu_percent: f32,
    memory: Usage,
    disk: Option<Usage>,
}

pub fn snapshot(data_dir: &Path) -> Info {
    let mut system = System::new();
    system.refresh_memory();
    system.refresh_cpu_usage();
    let cpu_percent = crate::stats::start(data_dir).cpu().unwrap_or_else(|| {
        thread::sleep(MINIMUM_CPU_UPDATE_INTERVAL);
        system.refresh_cpu_usage();
        system.global_cpu_usage()
    });

    let disks = Disks::new_with_refreshed_list();
    let disk = disks
        .iter()
        .filter(|d| data_dir.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().as_os_str().len())
        .map(|d| Usage {
            used: d.total_space().saturating_sub(d.available_space()),
            total: d.total_space(),
        });
    Info {
        version: crate::VERSION,
        hostname: System::host_name(),
        os: System::long_os_version(),
        arch: std::env::consts::ARCH,
        uptime: System::uptime(),
        cpu_cores: system.cpus().len(),
        cpu_percent,
        memory: Usage {
            used: system.used_memory(),
            total: system.total_memory(),
        },
        disk,
    }
}
