use serde_json::{Value, json};

use crate::fake::RECOVERY_KEY;

const GIB: u64 = 1024 * 1024 * 1024;
const COPYING: u32 = 4;

/// Answers the installer with made-up disks. Nothing is installed.
#[derive(Default)]
pub struct Installer {
    /// How often it was asked how it's going since it started.
    asked: Option<u32>,
}

fn probe() -> Value {
    let windows = json!({
        "path": "/dev/nvme0n1p3", "start": GIB, "size": 930 * GIB, "fstype": "ntfs", "label": "Windows", "system": "Windows",
        "shrink_to": 310 * GIB,
    });
    json!({
        "efi": true, "tpm": true, "secure_boot": true, "unlocks_itself": true, "min": 20 * GIB, "installs": [],
        "disks": [
            {
                "path": "/dev/nvme0n1", "model": "Acme NVMe 1 TB", "size": 931 * GIB, "table": "gpt", "systems": ["Windows"], "free": [],
                "partitions": [{ "path": "/dev/nvme0n1p1", "start": 1 << 20, "size": GIB / 2, "fstype": "vfat", "esp": true }, windows],
            },
            {
                "path": "/dev/sda", "model": "Acme SSD 500 GB", "size": 465 * GIB, "table": "gpt", "systems": [], "partitions": [],
                "free": [{ "start": 1 << 20, "size": 465 * GIB }],
            },
        ],
    })
}

impl Installer {
    pub fn answer(&mut self, request: &Value) -> Value {
        match request["type"].as_str() {
            Some("probe") => probe(),
            Some("install") => {
                self.asked = Some(0);
                Value::Null
            }
            Some("status") => self.status(),
            _ => Value::Null,
        }
    }

    fn status(&mut self) -> Value {
        let mut status = json!({ "state": "idle", "kind": "install", "progress": 0, "mok": true });
        let Some(asked) = &mut self.asked else { return status };
        *asked += 1;
        if *asked < COPYING {
            status["state"] = "running".into();
            status["step"] = "Copying innaticalOS".into();
            status["progress"] = (*asked as f32 / COPYING as f32).into();
        } else {
            status["state"] = "done".into();
            status["progress"] = 1.into();
            status["recovery_key"] = RECOVERY_KEY.into();
        }
        status
    }
}
