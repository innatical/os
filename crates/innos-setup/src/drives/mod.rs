#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
pub use linux::{finish, flush, list, open, settle};
#[cfg(target_os = "macos")]
pub use macos::{finish, flush, list, open, settle};
#[cfg(windows)]
pub use windows::{finish, flush, list, open, settle};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drive {
    pub id: String,
    pub name: String,
    pub size: u64,
}

/// Whether the drive is big enough that it's more likely a backup disk than a USB stick.
pub fn large(drive: &Drive) -> bool {
    drive.size > 256_000_000_000
}

/// A drive's size the way it's printed on the box, in decimal gigabytes.
pub fn size(bytes: u64) -> String {
    let gb = bytes as f64 / 1e9;
    if gb >= 1000. {
        format!("{:.1} TB", gb / 1000.)
    } else if gb >= 10. {
        format!("{gb:.0} GB")
    } else {
        format!("{gb:.1} GB")
    }
}

#[cfg(unix)]
fn run(program: &str, args: &[&str]) -> anyhow::Result<Vec<u8>> {
    let out = std::process::Command::new(program).args(args).output()?;
    if !out.status.success() {
        anyhow::bail!("{program} failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_like_the_label() {
        assert_eq!(size(32_015_679_488), "32 GB");
        assert_eq!(size(7_996_440_576), "8.0 GB");
        assert_eq!(size(2_000_398_934_016), "2.0 TB");
    }
}
