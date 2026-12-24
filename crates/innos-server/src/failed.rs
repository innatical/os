use axum::http::StatusCode;
use innos::error::AppError;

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

pub fn database_change(detail: String) -> AppError {
    AppError::Failed {
        status: StatusCode::CONFLICT,
        code: "database_change_refused",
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
