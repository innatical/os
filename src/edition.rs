use std::{fs, io, path::Path};

use axum::http::StatusCode;
use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Edition {
    Home,
    Pro,
    Enterprise,
}

const FILE: &str = "edition";

pub fn load(data_dir: &Path) -> Edition {
    match fs::read_to_string(data_dir.join(FILE))
        .as_deref()
        .map(str::trim)
    {
        Ok("pro") => Edition::Pro,
        _ => Edition::Home,
    }
}

pub fn save(data_dir: &Path, edition: Edition) -> Result<()> {
    let path = data_dir.join(FILE);
    match edition {
        Edition::Home => match fs::remove_file(path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        },
        Edition::Pro => Ok(fs::write(path, "pro")?),
        Edition::Enterprise => Err(AppError::Api(
            StatusCode::BAD_REQUEST,
            "edition_unavailable",
        )),
    }
}
