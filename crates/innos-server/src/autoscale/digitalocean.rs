use hyper::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{Keys, Reply, call};

pub(super) const API: &str = "https://api.digitalocean.com/v2";
const IMAGE: &str = "debian-13-x64";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DigitalOcean {
    pub region: String,
    pub size: String,
    pub image: Option<String>,
    pub vpc: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub ssh_keys: Vec<String>,
}

pub(super) fn headers(keys: &Keys) -> Result<Vec<(&'static str, String)>, String> {
    Ok(vec![
        (
            "authorization",
            format!("Bearer {}", keys.get("DIGITALOCEAN_TOKEN")?),
        ),
        ("content-type", "application/json".into()),
    ])
}

pub(super) fn problem(reply: &Reply) -> String {
    reply.json()["message"]
        .as_str()
        .map_or_else(|| reply.text(), str::to_owned)
}

impl DigitalOcean {
    pub fn body(&self, name: &str, script: &str) -> serde_json::Value {
        let mut tags = vec![name.to_owned(), "innos".to_owned()];
        tags.extend(self.tags.iter().cloned());
        // Ids have to be numbers, unlike an image's name or a key's fingerprint.
        let id = |text: &str| text.parse::<u64>().map_or_else(|_| json!(text), |id| json!(id));
        let mut body = json!({
            "name": name,
            "region": self.region,
            "size": self.size,
            "image": id(self.image.as_deref().unwrap_or(IMAGE)),
            "user_data": script,
            "tags": tags,
            "monitoring": true,
        });
        if let Some(vpc) = &self.vpc {
            body["vpc_uuid"] = json!(vpc);
        }
        if !self.ssh_keys.is_empty() {
            body["ssh_keys"] = self.ssh_keys.iter().map(|key| id(key)).collect();
        }
        body
    }

    pub(super) async fn create(&self, keys: &Keys, name: &str, script: &str) -> Result<(), String> {
        let body = serde_json::to_vec(&self.body(name, script)).map_err(|e| e.to_string())?;
        let reply = call(
            Method::POST,
            &format!("{API}/droplets"),
            &headers(keys)?,
            body,
        )
        .await?;
        if reply.status.is_success() {
            Ok(())
        } else {
            Err(problem(&reply))
        }
    }

    pub(super) async fn megabytes(&self, keys: &Keys) -> Result<Option<(u64, u64)>, String> {
        let url = format!("{API}/sizes?per_page=200");
        let reply = call(Method::GET, &url, &headers(keys)?, Vec::new()).await?;
        if !reply.status.is_success() {
            return Err(problem(&reply));
        }
        Ok(reply.json()["sizes"].as_array().into_iter().flatten().find_map(|size| {
            (size["slug"] == self.size.as_str())
                .then(|| Some((size["memory"].as_u64()?, size["vcpus"].as_u64()?)))?
        }))
    }

    pub(super) async fn delete(&self, keys: &Keys, name: &str) -> Result<(), String> {
        let headers = headers(keys)?;
        let reply = call(
            Method::DELETE,
            &format!("{API}/droplets?tag_name={name}"),
            &headers,
            Vec::new(),
        )
        .await?;
        if !reply.status.is_success() && reply.status != StatusCode::NOT_FOUND {
            return Err(problem(&reply));
        }
        let _ = call(
            Method::DELETE,
            &format!("{API}/tags/{name}"),
            &headers,
            Vec::new(),
        )
        .await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_each_droplet_with_its_own_name() {
        let cloud = DigitalOcean {
            region: "nyc3".into(),
            size: "s-2vcpu-4gb".into(),
            image: None,
            vpc: Some("vpc-1".into()),
            tags: vec!["web".into()],
            ssh_keys: Vec::new(),
        };
        let body = cloud.body("innos-abc", "#!/bin/sh");
        assert_eq!(body["tags"], json!(["innos-abc", "innos", "web"]));
        assert_eq!(body["image"], IMAGE);
        assert_eq!(body["vpc_uuid"], "vpc-1");
        assert!(body.get("ssh_keys").is_none());
        let keys = vec!["123".into(), "3b:16:bf".into()];
        let body = DigitalOcean { image: Some("456".into()), ssh_keys: keys, ..cloud }.body("innos-abc", "#!/bin/sh");
        assert_eq!((&body["image"], &body["ssh_keys"]), (&json!(456), &json!([123, "3b:16:bf"])));
    }
}
