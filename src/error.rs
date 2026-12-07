use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("{1}")]
    Api(StatusCode, &'static str),
    #[error("{0}")]
    Compose(String),
    #[error("innatical: {0}")]
    Innatical(String),
    #[error("docker: {0}")]
    Docker(String),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("app: {0}")]
    Native(String),
    #[error("git: {0}")]
    Git(String),
    #[error("{0}")]
    Internal(String),
}

pub type Result<T, E = AppError> = std::result::Result<T, E>;

impl AppError {
    pub fn internal(err: impl std::fmt::Display) -> Self {
        Self::Internal(err.to_string())
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, body) = match self {
            Self::Api(status, code) => (status, json!({ "error": code })),
            Self::Compose(output) => (
                StatusCode::BAD_GATEWAY,
                json!({ "error": "compose_failed", "detail": output }),
            ),
            Self::Native(detail) => (
                StatusCode::BAD_GATEWAY,
                json!({ "error": "app_failed", "detail": detail }),
            ),
            Self::Git(detail) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({ "error": "git_failed", "detail": detail }),
            ),
            Self::Innatical(reason) => {
                tracing::warn!(reason, "request to innatical failed");
                (
                    StatusCode::BAD_GATEWAY,
                    json!({ "error": "innatical_unreachable" }),
                )
            }
            Self::Docker(reason) => {
                tracing::warn!(reason, "docker request failed");
                (
                    StatusCode::BAD_GATEWAY,
                    json!({ "error": "docker_unavailable" }),
                )
            }
            err => {
                tracing::error!(error = %err, "request failed");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    json!({ "error": "server_error" }),
                )
            }
        };
        (status, Json(body)).into_response()
    }
}
