//! Keeps what `innos-companion` has to remember: the computer's key and each person's paired phones. Only
//! that person's desktop can ask for it, so their other programs can't pair a phone of their own.

use std::{
    fs, io,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::Arc,
};

use axum::{Extension, Json, Router, extract::State, http::StatusCode, routing::get};
use innos::{
    api::{AppState, Server},
    error::{AppError, Result},
    seats::Seat,
};
use serde_json::Value;

pub fn routes(server: Arc<Server>) -> Router {
    Router::new()
        .route("/desktop/companion", get(kept).put(keep))
        .with_state(server)
}

fn file(data: &Path, user: &str) -> PathBuf {
    data.join("companion").join(format!("{user}.json"))
}

fn read(data: &Path, user: &str) -> io::Result<Value> {
    match fs::read(file(data, user)) {
        Ok(kept) => Ok(serde_json::from_slice(&kept)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Value::Null),
        Err(e) => Err(e),
    }
}

fn write(data: &Path, user: &str, kept: &Value) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(data.join("companion"))?;
    innos::write_private(&file(data, user), &kept.to_string())
}

/// By account and not by Linux name, which someone else can get later.
async fn whose(state: &Server, seat: Option<Extension<Seat>>) -> Result<String> {
    let Some(Extension(Seat::User(linux))) = seat else {
        return Err(AppError::Api(StatusCode::FORBIDDEN, "forbidden"));
    };
    let user = state.auth.user_for_linux(&linux).await?;
    Ok(user
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "account_not_found"))?
        .id)
}

async fn kept(State(state): State<AppState>, seat: Option<Extension<Seat>>) -> Result<Json<Value>> {
    let user = whose(&state, seat).await?;
    read(&state.data_dir, &user)
        .map(Json)
        .map_err(AppError::internal)
}

async fn keep(
    State(state): State<AppState>,
    seat: Option<Extension<Seat>>,
    Json(body): Json<Value>,
) -> Result<StatusCode> {
    let user = whose(&state, seat).await?;
    write(&state.data_dir, &user, &body).map_err(AppError::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use serde_json::json;

    use super::*;

    #[test]
    fn each_persons_phones_are_kept_apart_and_private() {
        let data =
            std::env::temp_dir().join(format!("innos-kept-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&data).unwrap();
        write(&data, "sam", &json!({ "key": "a" })).unwrap();
        write(&data, "sam", &json!({ "key": "b" })).unwrap();
        let (sam, alex) = (read(&data, "sam").unwrap(), read(&data, "alex").unwrap());
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let modes = (mode(&data.join("companion")), mode(&file(&data, "sam")));
        fs::remove_dir_all(&data).unwrap();
        assert_eq!((sam, alex), (json!({ "key": "b" }), Value::Null));
        assert_eq!(modes, (0o700, 0o600));
    }
}
