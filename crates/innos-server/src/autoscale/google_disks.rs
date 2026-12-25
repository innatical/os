use std::time::Duration;

use hyper::{Method, StatusCode};
use serde_json::{Value, json};
use tokio::time::{Instant, sleep};

use super::{
    Keys, call,
    google::{API, Google, problem},
};
use crate::{
    deploy::disks::{DiskCloud, Found, GOOGLE, Machine},
    node::Hosted,
};

const METADATA: &str = "http://169.254.169.254/computeMetadata/v1/instance/?recursive=true";
const POLL: Duration = Duration::from_secs(2);
const WAIT: Duration = Duration::from_secs(5 * 60);

pub struct GoogleDisks {
    keys: Keys,
}

fn last(url: &str) -> &str {
    url.rsplit('/').next().unwrap_or_default()
}

pub async fn machine() -> Option<Machine> {
    let headers = [("metadata-flavor", "Google".to_owned())];
    let found = call(Method::GET, METADATA, &headers, Vec::new()).await.ok()?.json();
    Some(Machine {
        cloud: GOOGLE.into(),
        id: found["name"].as_str()?.to_owned(),
        zone: last(found["zone"].as_str()?).to_owned(),
        slots: None,
    })
}

fn odd() -> String {
    "Google Cloud's answer made no sense.".into()
}

fn found(zone: &str, disk: &Value) -> Option<Found> {
    let name = disk["name"].as_str()?;
    let users = disk["users"].as_array().map(Vec::as_slice).unwrap_or_default();
    Some(Found {
        id: format!("{zone}/{name}"),
        size: disk["sizeGb"].as_str()?.parse().ok()?,
        on: users.iter().filter_map(Value::as_str).map(|user| last(user).to_owned()).collect(),
        device: Some(format!("/dev/disk/by-id/google-{name}")),
        slot: None,
    })
}

fn failed(operation: &Value) -> Option<String> {
    let text = operation["error"]["errors"][0]["message"].as_str()?;
    Some(format!("Google Cloud said: {text}"))
}

fn parts(id: &str) -> Result<(&str, &str), String> {
    id.split_once('/').ok_or_else(|| format!("{id} isn't a Google Cloud disk."))
}

struct SignedIn {
    token: String,
    zone: String,
}

impl SignedIn {
    async fn ask(&self, method: Method, path: &str, body: Option<Value>) -> Result<Option<Value>, String> {
        let headers = [
            ("authorization", format!("Bearer {}", self.token)),
            ("content-type", "application/json".to_owned()),
        ];
        let body = body.map(|b| b.to_string().into_bytes()).unwrap_or_default();
        let reply = call(method, &format!("{}/{path}", self.zone), &headers, body).await?;
        match reply.status {
            StatusCode::NOT_FOUND => Ok(None),
            status if status.is_success() => Ok(Some(reply.json())),
            _ => Err(format!("Google Cloud said: {}", problem(&reply))),
        }
    }

    async fn change(&self, method: Method, path: &str, body: Option<Value>) -> Result<(), String> {
        let mut now = self
            .ask(method, path, body)
            .await?
            .ok_or("Google Cloud doesn't have the disk or its server any more.")?;
        let started = Instant::now();
        loop {
            if let Some(problem) = failed(&now) {
                return Err(problem);
            }
            if now["status"] == "DONE" {
                return Ok(());
            }
            if started.elapsed() > WAIT {
                return Err("Google Cloud is taking too long to change the disk.".into());
            }
            sleep(POLL).await;
            let operation = format!("operations/{}", now["name"].as_str().ok_or_else(odd)?);
            now = self.ask(Method::GET, &operation, None).await?.ok_or_else(odd)?;
        }
    }
}

impl GoogleDisks {
    pub async fn open(server: &Hosted) -> Result<Self, String> {
        let keys = super::disk_keys(server, &["GOOGLE_CREDENTIALS"]).await?;
        Ok(Self { keys })
    }

    async fn sign_in(&self, zone: &str) -> Result<SignedIn, String> {
        let (token, project) = Google::in_zone(zone).sign_in(&self.keys).await?;
        Ok(SignedIn { token, zone: format!("{API}/projects/{project}/zones/{zone}") })
    }
}

impl DiskCloud for GoogleDisks {
    async fn named(&self, name: &str, zone: &str) -> Result<Option<Found>, String> {
        let reply = self.sign_in(zone).await?.ask(Method::GET, &format!("disks/{name}"), None).await?;
        reply.map(|disk| found(zone, &disk).ok_or_else(odd)).transpose()
    }

    async fn get(&self, id: &str) -> Result<Option<Found>, String> {
        let (zone, name) = parts(id)?;
        self.named(name, zone).await
    }

    async fn create(&self, name: &str, zone: &str, size: u64) -> Result<Found, String> {
        let body = json!({
            "name": name,
            "sizeGb": size.to_string(),
            "type": format!("zones/{zone}/diskTypes/pd-balanced"),
            "description": "A service's volume on innaticalOS",
            "labels": { "innos": "disk" },
        });
        self.sign_in(zone).await?.change(Method::POST, "disks", Some(body)).await?;
        self.named(name, zone).await?.ok_or_else(odd)
    }

    async fn attach(&self, id: &str, _: &str, machine: &str) -> Result<(), String> {
        let (zone, name) = parts(id)?;
        let to = self.sign_in(zone).await?;
        let source = to.zone.trim_start_matches(API).trim_start_matches('/');
        let body = json!({ "source": format!("{source}/disks/{name}"), "deviceName": name });
        to.change(Method::POST, &format!("instances/{machine}/attachDisk"), Some(body)).await
    }

    async fn detach(&self, id: &str, _: &str, machine: &str) -> Result<(), String> {
        let (zone, name) = parts(id)?;
        let path = format!("instances/{machine}/detachDisk?deviceName={name}");
        self.sign_in(zone).await?.change(Method::POST, &path, None).await
    }

    async fn resize(&self, id: &str, _: &str, size: u64) -> Result<(), String> {
        let (zone, name) = parts(id)?;
        let body = json!({ "sizeGb": size.to_string() });
        self.sign_in(zone).await?.change(Method::POST, &format!("disks/{name}/resize"), Some(body)).await
    }

    async fn delete(&self, id: &str) -> Result<(), String> {
        let (zone, name) = parts(id)?;
        if self.named(name, zone).await?.is_none() {
            return Ok(());
        }
        self.sign_in(zone).await?.change(Method::DELETE, &format!("disks/{name}"), None).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_disks_and_failed_changes() {
        let mut disk = json!({ "name": "innos-a", "sizeGb": "10" });
        let free = found("us-central1-a", &disk).unwrap();
        assert_eq!((free.id.as_str(), free.size, free.on.len()), ("us-central1-a/innos-a", 10, 0));
        assert_eq!(free.device.as_deref(), Some("/dev/disk/by-id/google-innos-a"));
        disk["users"] = json!([format!("{API}/projects/acme/zones/us-central1-a/instances/nova")]);
        assert!(found("us-central1-a", &disk).unwrap().on.contains("nova"));
        assert!(found("us-central1-a", &json!({ "error": {} })).is_none());
        let operation = json!({ "status": "DONE", "error": { "errors": [{ "message": "No room" }] } });
        assert_eq!(failed(&operation).unwrap(), "Google Cloud said: No room");
        assert!(failed(&json!({ "status": "DONE" })).is_none());
    }
}
