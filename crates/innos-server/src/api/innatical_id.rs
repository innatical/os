use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use super::*;
use crate::{
    gate::{cookie, redirect, set_cookie},
    people,
    store::{Hosting as _, Link},
    visits,
};

const STATE: &str = "__Host-innos_id";
const LASTS: Duration = Duration::from_secs(10 * 60);

struct Pending {
    secret: String,
    linking: Option<String>,
    at: Instant,
}

static PENDING: Mutex<Option<HashMap<String, Pending>>> = Mutex::new(None);

fn remember(secret: String, linking: Option<String>) -> Result<String> {
    let state = visits::random()?;
    let mut pending = PENDING.lock().unwrap();
    let pending = pending.get_or_insert_with(HashMap::new);
    pending.retain(|_, p| p.at.elapsed() < LASTS);
    pending.insert(
        state.clone(),
        Pending {
            secret,
            linking,
            at: Instant::now(),
        },
    );
    Ok(state)
}

fn take(state: &str) -> Option<Pending> {
    PENDING
        .lock()
        .unwrap()
        .as_mut()?
        .remove(state)
        .filter(|p| p.at.elapsed() < LASTS)
}

pub(super) fn api(api: Router<AppState>) -> Router<AppState> {
    api.route(
        "/account/innatical-id",
        get(linked).post(link).delete(unlink),
    )
    .route("/innatical-id", get(availability))
}

pub(super) fn root(router: Router<AppState>) -> Router<AppState> {
    router
        .route("/_innos/sign-in", get(sign_in))
        .route("/_innos/link/{state}", get(go))
        .route("/_innos/callback", get(signed_in))
        .route("/_innos/link-callback", get(linked_back))
}

fn say(code: &str) -> Response {
    redirect(
        &format!("/#innatical-id-error={code}"),
        &[set_cookie(STATE, "", 0)],
    )
}

fn host(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(|h| h.split(':').next().unwrap_or(h).to_ascii_lowercase())
}

fn on_tailnet(state: &AppState, headers: &HeaderMap) -> Option<String> {
    let host = host(headers)?;
    state.tailscale.view().is_panel(&host).then_some(host)
}

async fn availability(State(state): State<AppState>, headers: HeaderMap) -> Json<Value> {
    Json(json!({ "available": available(&state, &headers).await }))
}

async fn available(state: &AppState, headers: &HeaderMap) -> bool {
    on_tailnet(state, headers).is_some()
        && matches!(state.core.auth.store().link().await, Ok(Some(_)))
        && matches!(state.core.auth.store().mode().await, Ok(Mode::Local))
}

async fn to_cloud(
    state: &AppState,
    headers: &HeaderMap,
    linking: Option<String>,
) -> Result<Response> {
    let store = state.core.auth.store();
    if store.mode().await? != Mode::Local {
        return Ok(say("not_linked"));
    }
    let Some(link) = store.link().await? else {
        return Ok(say("not_linked"));
    };
    let Some(host) = on_tailnet(state, headers) else {
        return Ok(say("needs_tailnet_name"));
    };
    let Some(cloud_url) = state.remote.sign_in_url().await else {
        return Ok(say("cloud_unreachable"));
    };
    let secret = visits::random()?;
    let nonce = visits::nonce(&secret);
    let (at, signature) = state.remote.vouch_for_host(&link, &host, &nonce)?;
    let mut url = format!(
        "{cloud_url}/open?server={}&nonce={nonce}&host={host}&host_at={at}&host_sig={signature}",
        link.server_id
    );
    if linking.is_some() {
        url.push_str("&purpose=link");
    }
    let state = remember(secret, linking)?;
    Ok(redirect(
        &url,
        &[set_cookie(STATE, &state, LASTS.as_secs())],
    ))
}

async fn sign_in(State(state): State<AppState>, headers: HeaderMap) -> Result<Response> {
    to_cloud(&state, &headers, None).await
}

async fn go(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response> {
    let Some(pending) = take(&id).and_then(|p| p.linking) else {
        return Ok(say("link_expired"));
    };
    to_cloud(&state, &headers, Some(pending)).await
}

#[derive(Deserialize)]
struct Back {
    token: String,
}

async fn back(
    state: &AppState,
    headers: &HeaderMap,
    token: &str,
    linking: bool,
) -> Result<std::result::Result<(Link, visits::Visitor, Option<String>), Response>> {
    let refused = || say("sign_in_failed");
    let store = state.core.auth.store();
    let pending = cookie(headers, STATE).and_then(|id| take(&id));
    let (Some(pending), Some(link), Some(host)) =
        (pending, store.link().await?, on_tailnet(state, headers))
    else {
        return Ok(Err(refused()));
    };
    if pending.linking.is_some() != linking {
        return Ok(Err(refused()));
    }
    let Some(visitor) = state
        .remote
        .visitor(token, &host, &link, &pending.secret)
        .await
    else {
        return Ok(Err(refused()));
    };
    if visitor.purpose.as_deref() != linking.then_some("link") {
        return Ok(Err(refused()));
    }
    Ok(Ok((link, visitor, pending.linking)))
}

async fn signed_in(
    State(state): State<AppState>,
    headers: HeaderMap,
    Device(device): Device,
    Query(query): Query<Back>,
) -> Result<Response> {
    let (link, visitor, _) =match back(&state, &headers, &query.token, false).await? {
        Ok(found) => found,
        Err(refused) => return Ok(refused),
    };
    let auth = &state.core.auth;
    let Some(user) = people::account_for(auth.store(), auth.accounts(), &link, &visitor).await?
    else {
        return Ok(say("no_account"));
    };
    state.remote.learn_roles(&visitor).await?;
    let session = auth.session_for(&user.id, device.as_deref()).await?;
    Ok(redirect(
        &format!("/#innos-token={session}"),
        &[set_cookie(STATE, "", 0)],
    ))
}

async fn linked_back(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<Back>,
) -> Result<Response> {
    let (link, visitor, user) = match back(&state, &headers, &query.token, true).await? {
        Ok(found) => found,
        Err(refused) => return Ok(refused),
    };
    let Some(user) = user else {
        return Ok(say("id_taken"));
    };
    let store = state.core.auth.store();
    if store
        .user_by_cloud_id(&visitor.account_id)
        .await?
        .is_some_and(|other| other.id != user)
    {
        return Ok(say("sign_in_failed"));
    }
    store.set_cloud_id(&user, Some(&visitor.account_id)).await?;
    let member =
        visitor.account_id == link.account_id || store.member(&visitor.account_id).await?.is_some();
    if !member && let Some(email) = &visitor.email {
        if let Err(error) = state.remote.invite(email).await {
            tracing::warn!(%error, "letting a linked innaticalID through innaticalCloud");
        }
    }
    Ok(redirect(
        "/#innatical-id=linked",
        &[set_cookie(STATE, "", 0)],
    ))
}

async fn linked(State(state): State<AppState>, Anyone(user): Anyone) -> Result<Json<Value>> {
    let store = state.core.auth.store();
    let (id, link) = (store.cloud_id_of(&user.id).await?, store.link().await?);
    let email = match (&id, &link) {
        (Some(id), Some(link)) if *id == link.account_id => Some(link.account_email.clone()),
        (Some(id), _) => store.member(id).await?.map(|member| member.email),
        (None, _) => None,
    };
    Ok(Json(json!({
        "linked": id.is_some(),
        "cloud": link.is_some(),
        "email": email,
    })))
}

async fn link(
    State(state): State<AppState>,
    headers: HeaderMap,
    Anyone(user): Anyone,
) -> Result<Json<Value>> {
    let store = state.core.auth.store();
    if store.mode().await? != Mode::Local || store.link().await?.is_none() {
        return Err(AppError::Api(StatusCode::CONFLICT, "not_linked"));
    }
    if on_tailnet(&state, &headers).is_none() {
        return Err(AppError::Api(StatusCode::CONFLICT, "needs_tailnet_name"));
    }
    let id = remember(String::new(), Some(user.id))?;
    Ok(Json(json!({ "url": format!("/_innos/link/{id}") })))
}

async fn unlink(State(state): State<AppState>, Anyone(user): Anyone) -> Result<StatusCode> {
    let store = state.core.auth.store();
    if store.password_of(&user.id).await?.is_none() {
        return Err(AppError::Api(StatusCode::CONFLICT, "no_password"));
    }
    store.set_cloud_id(&user.id, None).await?;
    Ok(StatusCode::NO_CONTENT)
}
