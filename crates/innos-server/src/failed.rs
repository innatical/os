use axum::http::StatusCode;
use innos::error::AppError;

pub fn told(error: &AppError) -> String {
    match error {
        AppError::Failed { detail, shown: true, .. } => detail.clone(),
        error => error.to_string(),
    }
}

const PROGRESS: [&str; 24] = [
    "Building", "Built", "Created", "Creating", "Exited", "Healthy", "Killed", "Killing",
    "Paused", "Pausing", "Pulled", "Pulling", "Recreate", "Recreated", "Removed", "Removing",
    "Restarting", "Running", "Started", "Starting", "Stopped", "Stopping", "Unpaused", "Waiting",
];

/// What docker compose said went wrong, without its progress and without saying it twice.
fn plain(output: &str) -> String {
    let mut kept: Vec<&str> = Vec::new();
    for line in output.lines() {
        let mut said = line.trim_end();
        let told = said
            .trim_start()
            .split_once(' ')
            .filter(|(what, _)| matches!(*what, "Container" | "Network" | "Volume" | "Image"))
            .and_then(|(_, rest)| rest.trim_start().split_once(' '))
            .map(|(_, rest)| rest.trim_start());
        if let Some(told) = told {
            if told == "Error" || PROGRESS.contains(&told) {
                continue;
            }
            if told.starts_with("Error ") {
                said = told;
            }
        }
        if said.starts_with("Error ") && kept.contains(&said) {
            continue;
        }
        kept.push(said);
    }
    let kept = kept.join("\n").trim().to_owned();
    if kept.is_empty() {
        output.trim().to_owned()
    } else {
        kept
    }
}

pub fn compose(detail: String) -> AppError {
    AppError::Failed {
        status: StatusCode::BAD_GATEWAY,
        code: "compose_failed",
        detail: plain(&detail),
        shown: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_errors_leave_out_progress_and_repeats() {
        let said = " Container innos-api-api-2-1  Starting \n Container innos-api-api-1-1  Started \n Container innos-api-api-2-1  Error response from daemon: no space left\nError response from daemon: no space left";
        assert_eq!(plain(said), "Error response from daemon: no space left");
        assert_eq!(plain("  line one\nline two\n"), "line one\nline two");
        assert_eq!(plain(" Container a  Starting"), "Container a  Starting");
        assert_eq!(plain("Container for api is broken"), "Container for api is broken");
    }
}

pub fn docker(detail: String) -> AppError {
    AppError::Failed {
        status: StatusCode::BAD_GATEWAY,
        code: "docker_unavailable",
        detail,
        shown: false,
    }
}

pub fn git(detail: String) -> AppError {
    AppError::Failed {
        status: StatusCode::UNPROCESSABLE_ENTITY,
        code: "git_failed",
        detail,
        shown: true,
    }
}

pub fn disk(detail: String) -> AppError {
    AppError::Failed {
        status: StatusCode::BAD_GATEWAY,
        code: "disk_failed",
        detail,
        shown: true,
    }
}

pub fn database_change(detail: String) -> AppError {
    AppError::Failed {
        status: StatusCode::CONFLICT,
        code: "database_change_refused",
        detail,
        shown: true,
    }
}

pub fn unreadable() -> AppError {
    AppError::Failed {
        status: StatusCode::SERVICE_UNAVAILABLE,
        code: "deploy_unreadable",
        detail: "This server can't read the deploy file. A newer version of innaticalOS probably wrote it, so update this server.".into(),
        shown: true,
    }
}

pub fn servers_behind(names: &[String]) -> AppError {
    behind_on("This deploy file uses something new that not every server can read.", names)
}

pub fn behind_on(what: &str, names: &[String]) -> AppError {
    let names = match names {
        [rest @ .., last] if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        one => one.concat(),
    };
    AppError::Failed {
        status: StatusCode::CONFLICT,
        code: "servers_behind",
        detail: format!("{what} Update {names} first."),
        shown: true,
    }
}

pub fn repository(detail: String) -> AppError {
    AppError::Failed {
        status: StatusCode::FORBIDDEN,
        code: "wrong_repository",
        detail,
        shown: true,
    }
}

pub fn not_the_writer(detail: String) -> AppError {
    AppError::Failed {
        status: StatusCode::CONFLICT,
        code: "not_the_writer",
        detail,
        shown: true,
    }
}
