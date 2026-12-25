use std::{collections::BTreeMap, sync::atomic::AtomicUsize};

use http_body_util::{BodyExt, Full, Limited};
use hyper::{Method, Request, StatusCode, body::Bytes, client::conn::http1, header};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};

use super::{ServiceSpec, Spec, container::references};
use crate::node::Hosted;

const MOST: usize = 1024 * 1024;

/// Where the cluster sends requests of its own, a service in the deploy file or an address outside.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum To {
    Service(String),
    Url(String),
}

impl To {
    pub fn port(&self, spec: &Spec) -> u16 {
        match self {
            Self::Service(service) => spec.services.get(service).and_then(ServiceSpec::port).unwrap_or(80),
            Self::Url(_) => 0,
        }
    }

    /// `place` is the part of the deploy file it's in, like `disks.san`.
    pub fn read(
        place: &str,
        service: Option<String>,
        url: Option<String>,
        services: &BTreeMap<String, ServiceSpec>,
        problem: &mut impl FnMut(String),
    ) -> Option<Self> {
        match (service, url) {
            (Some(service), None) => {
                match services.get(&service) {
                    None => problem(format!("There's no service called {service}, which [{place}] names.")),
                    Some(spec) if spec.port().is_none() => {
                        problem(format!("Give {service} a port, so the cluster can reach it for [{place}]."));
                    }
                    Some(_) => {}
                }
                Some(Self::Service(service))
            }
            (None, Some(url)) => Some(Self::Url(url)),
            _ => {
                problem(format!("Set either service or url in [{place}], to say where it runs."));
                None
            }
        }
    }
}

/// The name in a reference like `${TOKEN}`.
pub fn secret_in(text: &str) -> Option<String> {
    match references(text)[..] {
        [secret] if text == format!("${{{secret}}}") => Some(secret.to_owned()),
        _ => None,
    }
}

pub async fn secret(server: &Hosted, name: &str) -> Result<String, String> {
    match server.vaults.server_secret(name).await {
        Ok(Some(value)) => Ok(value.trim().to_owned()),
        Ok(None) => Err(format!("It needs {name}. Add it to the server vault.")),
        Err(_) => Err("This server can't open the server vault yet.".into()),
    }
}

pub struct Sent {
    pub method: Method,
    pub path: String,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

pub async fn send(server: &Hosted, to: &To, port: u16, sent: Sent) -> Result<(StatusCode, Vec<u8>), String> {
    let Sent { method, path, mut headers, body } = sent;
    headers.push(("content-type", "application/json".to_owned()));
    let service = match to {
        To::Url(url) => {
            let reply = crate::autoscale::call(method, &format!("{url}{path}"), &headers, body).await?;
            return Ok((reply.status, reply.body));
        }
        To::Service(service) => service,
    };
    let stream = crate::mesh::open(server, service, port, &AtomicUsize::new(0), true)
        .await
        .map_err(|_| format!("{service} isn't running."))?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await.map_err(|e| e.to_string())?;
    tokio::spawn(connection);
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, format!("{service}.innos"));
    for (name, value) in headers {
        request = request.header(name, value);
    }
    let request = request.body(Full::new(Bytes::from(body))).map_err(|e| e.to_string())?;
    let response = sender.send_request(request).await.map_err(|e| e.to_string())?;
    let status = response.status();
    let body = Limited::new(response.into_body(), MOST).collect().await.map_err(|e| e.to_string())?;
    Ok((status, body.to_bytes().to_vec()))
}
