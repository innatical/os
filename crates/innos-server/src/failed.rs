use axum::http::StatusCode;
use innos::error::AppError;

pub fn told(error: &AppError) -> String {
    match error {
        AppError::Failed { detail, shown: true, .. } => detail.clone(),
        error => error.to_string(),
    }
}

pub fn compose(detail: String) -> AppError {
    AppError::Failed {
        status: StatusCode::BAD_GATEWAY,
        code: "compose_failed",
        detail,
        shown: true,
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
