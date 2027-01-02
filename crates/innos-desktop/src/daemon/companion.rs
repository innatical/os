//! Keeps what `innos-companion` has to remember: the computer's key and each person's paired phones. Only
//! that person's desktop can ask for it, so their other programs can't pair a phone of their own.

use std::{
    collections::HashMap,
    fs, io,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Extension, Json, Router,
    extract::State,
    http::StatusCode,
    routing::{get, post},
};
use innos::{
    api::{AppState, Server},
    cloud::Cloud,
    error::{AppError, Result},
    seats::Seat,
    store::Store,
};
use innos_desktop_protocol::AccountPhones;
use serde::Deserialize;
use serde_json::Value;

const LASTS: Duration = Duration::from_secs(3600);

pub fn routes(server: Arc<Server>) -> Router {
    Router::new()
        .route("/desktop/companion", get(kept).put(keep))
        .route("/desktop/companion/account", post(account))
        .route("/desktop/companion/sign-out", post(sign_out))
        .layer(Extension(Arc::new(Meetings::default())))
        .with_state(server)
}

#[derive(Deserialize)]
pub struct Computer {
    pub key: String,
    pub name: String,
    /// Whether to ask innatical again, rather than use an answer from the last hour.
    #[serde(default)]
    pub now: bool,
}

struct Met {
    /// Which sign-in, key and name it's for.
    asked: (String, i64, String, String),
    at: Instant,
    phones: AccountPhones,
}

/// What innatical last said about each person's phones.
#[derive(Default)]
pub struct Meetings(Mutex<HashMap<String, Met>>);

impl Meetings {
    /// Nothing if the person isn't signed in to an innaticalID.
    pub async fn phones(
        &self,
        cloud: &Cloud,
        store: &Store,
        user: &str,
        computer: Computer,
    ) -> Result<Option<AccountPhones>> {
        let (Some(account), Some(_)) = (
            store.cloud_account(user).await?,
            store.cloud_refresh_token(user).await?,
        ) else {
            self.0.lock().unwrap().remove(user);
            return Ok(None);
        };
        let Computer { key, name, now } = computer;
        let asked = (account.id, account.signed_in_at, key, name);
        if !now
            && let Some(met) = self.0.lock().unwrap().get(user)
            && met.asked == asked
            && met.at.elapsed() < LASTS
        {
            return Ok(Some(met.phones.clone()));
        }
        let phones: AccountPhones = match cloud.nearby(user, &asked.2, &asked.3).await {
            Ok(phones) => serde_json::from_value(phones).map_err(AppError::internal)?,
            Err(AppError::Api(_, "not_signed_in")) => return Ok(None),
            Err(error) => return Err(error),
        };
        let met = Met {
            asked,
            at: Instant::now(),
            phones: phones.clone(),
        };
        self.0.lock().unwrap().insert(user.to_owned(), met);
        Ok(Some(phones))
    }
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

async fn account(
    State(state): State<AppState>,
    seat: Option<Extension<Seat>>,
    Extension(meetings): Extension<Arc<Meetings>>,
    Json(computer): Json<Computer>,
) -> Result<Json<Option<AccountPhones>>> {
    let user = whose(&state, seat).await?;
    meetings
        .phones(&state.cloud, state.auth.store(), &user, computer)
        .await
        .map(Json)
}

#[derive(Deserialize)]
struct PhoneKey {
    key: String,
}

async fn sign_out(
    State(state): State<AppState>,
    seat: Option<Extension<Seat>>,
    Json(PhoneKey { key }): Json<PhoneKey>,
) -> Result<StatusCode> {
    let user = whose(&state, seat).await?;
    state.cloud.sign_out_nearby(&user, &key).await?;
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
