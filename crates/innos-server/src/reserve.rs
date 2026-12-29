use std::{fs, io, path::Path};

use tokio::process::Command;

const MB: u64 = 1 << 20;
const GB: u64 = 1 << 30;
const OWN: &str = "innos.slice";
const OTHERS: [&str; 2] = ["system.slice", "user.slice"];

/// The most everything except innos can use, which leaves room for it to keep voting.
fn ceiling(total: u64) -> u64 {
    total.saturating_sub((128 * MB + total / 16).min(GB))
}

fn protected(total: u64) -> u64 {
    (total / 8).clamp(128 * MB, 512 * MB)
}

/// Keeps other programs on the server from starving innos, which has to answer the cluster within a second.
pub async fn keep_reserved() {
    if let Err(error) = lock_program() {
        tracing::warn!(%error, "keeping innos in memory");
    }
    let ours = fs::read_to_string("/proc/self/cgroup").is_ok_and(|groups| groups.contains(OWN));
    if !ours || !Path::new("/run/systemd/system").is_dir() {
        return;
    }
    let mut system = sysinfo::System::new();
    system.refresh_memory();
    let total = system.total_memory();
    let own = [
        "CPUWeight=1000".to_owned(),
        "IOWeight=1000".to_owned(),
        format!("MemoryMin={}", protected(total)),
    ];
    set(OWN, &own).await;
    for slice in OTHERS {
        set(slice, &[format!("MemoryMax={}", ceiling(total))]).await;
    }
}

async fn set(slice: &str, properties: &[String]) {
    let done = Command::new("systemctl")
        .args(["set-property", "--runtime", slice])
        .args(properties)
        .output()
        .await;
    let error = match done {
        Ok(output) if output.status.success() => return,
        Ok(output) => String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        Err(error) => error.to_string(),
    };
    tracing::warn!(slice, error, "holding back room for innos");
}

fn program_ranges(maps: &str, program: &str) -> Vec<(usize, usize)> {
    maps.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let (start, end) = fields.next()?.split_once('-')?;
            let writable = fields.next()?.contains('w');
            (!writable && fields.nth(3) == Some(program)).then_some(())?;
            let address = |text| usize::from_str_radix(text, 16).ok();
            Some((address(start)?, address(end)?))
        })
        .collect()
}

fn lock_program() -> io::Result<()> {
    let program = std::env::current_exe()?;
    let maps = fs::read_to_string("/proc/self/maps")?;
    for (start, end) in program_ranges(&maps, &program.to_string_lossy()) {
        if unsafe { libc::mlock(start as *const libc::c_void, end - start) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deploy::room::Room;

    #[test]
    fn services_that_were_given_room_fit_under_the_ceiling() {
        for total in [GB, 2 * GB, 4 * GB, 16 * GB, 64 * GB, 512 * GB] {
            assert!(Room::usable(total, 2).memory <= ceiling(total), "{total}");
            assert!(total - ceiling(total) >= protected(total).min(192 * MB), "{total}");
        }
        assert_eq!(ceiling(64 * GB), 63 * GB);
    }

    #[test]
    fn only_the_programs_own_code_is_locked() {
        let maps = "00200000-014b5000 r--p 00000000 fe:01 35  /usr/local/bin/innos\n\
                    014c4000-04f0b000 r-xp 012b4000 fe:01 35  /usr/local/bin/innos\n\
                    04f1a000-050c7000 rw-p 04cfa000 fe:01 35  /usr/local/bin/innos\n\
                    7f000000-7f001000 r-xp 00000000 fe:01 36  /usr/lib/libc.so\n\
                    7f100000-7f200000 r--p 00000000 00:00 0\n";
        assert_eq!(
            program_ranges(maps, "/usr/local/bin/innos"),
            [(0x200000, 0x14b5000), (0x14c4000, 0x4f0b000)]
        );
    }
}
