use std::{path::Path, process::Command};

pub fn managed() -> bool {
    crate::machine::managed() && Path::new("/usr/bin/systemctl").exists()
}

pub fn act(verb: &str) -> std::io::Result<()> {
    let status = Command::new("systemctl").arg(verb).status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "systemctl {verb} failed: {status}"
        )))
    }
}
