use std::{collections::BTreeMap, time::Duration};

use hyper::{Method, StatusCode};
use serde_json::{Value, json};
use tokio::time::{Instant, sleep};

use super::{Keys, call, digitalocean};
use crate::{
    deploy::disks::{DiskCloud, Found},
    node::Hosted,
};

const POLL: Duration = Duration::from_secs(2);
const ACTION_WAIT: Duration = Duration::from_secs(5 * 60);
const TOKEN: &str = "DIGITALOCEAN_TOKEN";

pub struct DigitalOceanDisks {
    keys: Keys,
}

fn odd() -> String {
    "DigitalOcean's answer made no sense.".into()
}

fn found(volume: &Value) -> Option<Found> {
    let on = volume["droplet_ids"].as_array()?;
    Some(Found {
        id: volume["id"].as_str()?.to_owned(),
        size: volume["size_gigabytes"].as_u64()?,
        on: on.iter().filter_map(Value::as_u64).map(|id| id.to_string()).collect(),
        device: None,
        slot: None,
    })
}

/// A volume that was just made has null for its Droplets, not an empty list.
fn created(mut reply: Value) -> Option<Found> {
    let volume = reply.get_mut("volume")?;
    if volume.get("droplet_ids").is_some_and(Value::is_null) {
        volume["droplet_ids"] = json!([]);
    }
    found(volume)
}

fn droplet(machine: &str) -> Result<u64, String> {
    machine.parse().map_err(|_| format!("{machine} isn't a Droplet."))
}

impl DigitalOceanDisks {
    pub async fn open(server: &Hosted) -> Result<Self, String> {
        match server.vaults.server_secret(TOKEN).await {
            Ok(Some(value)) => Ok(Self {
                keys: Keys(BTreeMap::from([(TOKEN, value.trim().to_owned())])),
            }),
            Ok(None) => Err(format!("Cloud disks need {TOKEN}. Add it to the server vault.")),
            Err(_) => Err("This server can't open the server vault yet.".into()),
        }
    }

    async fn ask(&self, method: Method, path: &str, body: Option<Value>) -> Result<Option<Value>, String> {
        let body = body.map(|b| b.to_string().into_bytes()).unwrap_or_default();
        let url = format!("{}{path}", digitalocean::API);
        let reply = call(method, &url, &digitalocean::headers(&self.keys)?, body).await?;
        match reply.status {
            StatusCode::NOT_FOUND => Ok(None),
            status if status.is_success() => Ok(Some(reply.json())),
            _ => Err(format!("DigitalOcean said: {}", digitalocean::problem(&reply))),
        }
    }

    async fn act(&self, id: &str, action: Value) -> Result<(), String> {
        let path = format!("/volumes/{id}/actions");
        let gone = || "DigitalOcean doesn't have the disk any more.".to_owned();
        let mut now = self.ask(Method::POST, &path, Some(action)).await?.ok_or_else(gone)?;
        let action = now["action"]["id"].as_u64().ok_or_else(odd)?;
        let started = Instant::now();
        loop {
            match now["action"]["status"].as_str() {
                Some("completed") => return Ok(()),
                Some("errored") => return Err("DigitalOcean couldn't change the disk.".into()),
                _ if started.elapsed() > ACTION_WAIT => {
                    return Err("DigitalOcean is taking too long to change the disk.".into());
                }
                _ => sleep(POLL).await,
            }
            let path = format!("{path}/{action}");
            now = self.ask(Method::GET, &path, None).await?.ok_or_else(gone)?;
        }
    }
}

impl DiskCloud for DigitalOceanDisks {
    async fn named(&self, name: &str, zone: &str) -> Result<Option<Found>, String> {
        let path = format!("/volumes?name={name}&region={zone}");
        let listed = self.ask(Method::GET, &path, None).await?.ok_or_else(odd)?;
        let volumes = listed["volumes"].as_array().ok_or_else(odd)?;
        match volumes.iter().find(|volume| volume["name"] == name) {
            Some(volume) => found(volume).map(Some).ok_or_else(odd),
            None => Ok(None),
        }
    }

    async fn get(&self, id: &str) -> Result<Option<Found>, String> {
        match self.ask(Method::GET, &format!("/volumes/{id}"), None).await? {
            Some(reply) => found(&reply["volume"]).map(Some).ok_or_else(odd),
            None => Ok(None),
        }
    }

    async fn create(&self, name: &str, zone: &str, size: u64) -> Result<Found, String> {
        let body = json!({
            "name": name,
            "region": zone,
            "size_gigabytes": size,
            "description": "A service's volume on innaticalOS",
            "tags": ["innos"],
        });
        let made = self.ask(Method::POST, "/volumes", Some(body)).await?.ok_or_else(odd)?;
        created(made).ok_or_else(odd)
    }

    async fn attach(&self, id: &str, zone: &str, machine: &str) -> Result<(), String> {
        let action = json!({ "type": "attach", "droplet_id": droplet(machine)?, "region": zone });
        self.act(id, action).await
    }

    async fn detach(&self, id: &str, zone: &str, machine: &str) -> Result<(), String> {
        let action = json!({ "type": "detach", "droplet_id": droplet(machine)?, "region": zone });
        self.act(id, action).await
    }

    async fn resize(&self, id: &str, zone: &str, size: u64) -> Result<(), String> {
        let action = json!({ "type": "resize", "size_gigabytes": size, "region": zone });
        self.act(id, action).await
    }

    async fn delete(&self, id: &str) -> Result<(), String> {
        self.ask(Method::DELETE, &format!("/volumes/{id}"), None).await.map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_where_a_volume_is_attached() {
        let volume = json!({ "id": "a", "size_gigabytes": 10, "droplet_ids": [12, 13] });
        let on: Vec<String> = found(&volume).unwrap().on.into_iter().collect();
        assert_eq!(on, ["12", "13"]);
        assert!(found(&json!({ "id": "a", "size_gigabytes": 10 })).is_none());
        assert!(found(&json!({ "message": "slow down" })).is_none());
        let new = json!({ "id": "a", "size_gigabytes": 10, "droplet_ids": null });
        assert!(found(&new).is_none(), "only a new volume is surely free");
        assert!(created(json!({ "volume": new })).unwrap().on.is_empty());
        assert!(created(json!({ "message": "slow down" })).is_none());
    }
}
