use std::{collections::BTreeMap, net::SocketAddr, time::Duration};

use aws_lc_rs::{constant_time::verify_slices_are_equal, hmac};
use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use hyper::{body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::TcpStream;

use crate::{
    deploy::api::{TOKEN_ENV, URL, URL_ENV},
    node::{Hosted, Node},
};
use innos::{
    auth,
    error::{AppError, Result},
    roles::Caller,
    store::User,
};

pub const KEY: &str = "INNOS_API_KEY";
const PREFIX: &str = "inns_";
const PATH: &str = "/api/v1";

/// The leader makes the key every service's token comes from. Deleting it from the server vault replaces them all.
pub async fn set_up(server: &Hosted) -> Result<()> {
    if server.vaults.server_secret(KEY).await?.is_none() {
        crate::offsite::set_secret(server, KEY, &crate::visits::random()?).await?;
        tracing::info!("made the key for services' tokens");
    }
    Ok(())
}

fn token(key: &str, service: &str) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, key.as_bytes());
    let signed = hmac::sign(&key, format!("service token {service}").as_bytes());
    let signed: String = signed.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    format!("{PREFIX}{service}.{signed}")
}

fn service_of<'a>(key: &str, sent: &'a str) -> Option<&'a str> {
    let service = sent.strip_prefix(PREFIX)?.split_once('.')?.0;
    verify_slices_are_equal(token(key, service).as_bytes(), sent.as_bytes()).ok()?;
    Some(service)
}

pub fn env(key: &str, service: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        (TOKEN_ENV.to_owned(), token(key, service)),
        (URL_ENV.to_owned(), URL.to_owned()),
    ])
}

/// Permissions come from the deploy file each time, so taking `api` out of it is enough to stop a token.
async fn caller(server: &Hosted, sent: &str) -> Result<Caller> {
    let unknown = || AppError::Api(StatusCode::UNAUTHORIZED, "unauthenticated");
    let key = server.vaults.server_secret(KEY).await?.ok_or_else(unknown)?;
    let service = service_of(&key, sent).ok_or_else(unknown)?;
    let reading = server.cluster.deploy_reading().await;
    let reach = reading.spec().and_then(|spec| spec.api_reach(service)).ok_or_else(unknown)?;
    Ok(Caller {
        user: User {
            id: auth::token_id(&format!("service:{service}")),
            username: format!("{service} (service)"),
            role: auth::LIMITED.into(),
        },
        reach,
        by: format!("the {service} service"),
    })
}

async fn answer(server: &Node, peer: SocketAddr, request: hyper::Request<Incoming>) -> Response {
    let mut request = request.map(Body::new);
    let path = request.uri().path();
    if !path.strip_prefix(PATH).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')) {
        return AppError::Api(StatusCode::NOT_FOUND, "not_found").into_response();
    }
    let sent = request.headers_mut().remove(header::AUTHORIZATION);
    let sent = sent.as_ref().and_then(|value| value.to_str().ok()?.strip_prefix("Bearer "));
    let caller = match caller(server, sent.unwrap_or_default()).await {
        Ok(caller) => caller,
        Err(error) => return error.into_response(),
    };
    request.headers_mut().remove(header::COOKIE);
    request.extensions_mut().insert(caller);
    request.extensions_mut().insert(ConnectInfo(peer));
    server.cluster.answer(request).await
}

/// Serves the API to services on their own network, which is the only place their tokens work.
pub async fn serve(server: &Node, peer: SocketAddr, socket: TcpStream) -> Result<()> {
    let service = service_fn(move |request| async move {
        Ok::<_, std::convert::Infallible>(answer(server, peer, request).await)
    });
    http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(60))
        .serve_connection(TokioIo::new(socket), service)
        .await
        .map_err(AppError::internal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_only_stands_for_its_own_service() {
        let mine = token("key", "report");
        assert_eq!(service_of("key", &mine), Some("report"));
        assert_eq!(service_of("other", &mine), None);
        assert_eq!(service_of("key", &mine.replace("report", "deployer")), None);
        assert_eq!(service_of("key", &format!("{mine}0")), None);
        assert_eq!(service_of("key", "innd_report.00"), None);
    }
}
