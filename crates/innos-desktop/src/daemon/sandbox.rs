use std::{
    fs, io,
    path::Path,
    process::{Command, ExitStatus},
};

const OVERRIDES: &str = "/var/lib/flatpak/overrides/global";
const SERVICE: &str = "com.innatical.os";

/// Lets Flatpak apps reach the desktop's own D-Bus service, which their sandbox otherwise hides.
pub fn open_service() {
    if !Path::new("/usr/bin/flatpak").exists()
        || mentioned(&fs::read_to_string(OVERRIDES).unwrap_or_default())
    {
        return;
    }
    std::thread::spawn(|| match allow() {
        Ok(status) if status.success() => {}
        Ok(status) => tracing::warn!(%status, "couldn't let Flatpak apps reach {SERVICE}"),
        Err(error) => tracing::warn!(%error, "couldn't let Flatpak apps reach {SERVICE}"),
    });
}

/// Someone may have turned it off on purpose, which stays.
fn mentioned(overrides: &str) -> bool {
    overrides.lines().any(|line| {
        line.split('=')
            .next()
            .is_some_and(|name| name.trim() == SERVICE)
    })
}

fn allow() -> io::Result<ExitStatus> {
    Command::new("flatpak")
        .args(["override", "--system", &format!("--talk-name={SERVICE}")])
        .status()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_a_choice_someone_made() {
        assert!(!mentioned("[Context]\nfilesystems=xdg-data/themes:ro;\n"));
        assert!(mentioned("[Session Bus Policy]\ncom.innatical.os=talk\n"));
        assert!(mentioned("[Session Bus Policy]\ncom.innatical.os=none\n"));
    }
}
