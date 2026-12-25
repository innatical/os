use aws_lc_rs::{
    rand::SystemRandom,
    signature::{RSA_PKCS1_SHA256, RsaKeyPair},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hyper::{Method, StatusCode};
use rustls_pki_types::{PrivateKeyDer, pem::PemObject};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Keys, Reply, call, form, plain};

pub(super) const API: &str = "https://compute.googleapis.com/compute/v1";
const TOKEN: &str = "https://oauth2.googleapis.com/token";
const SCOPE: &str = "https://www.googleapis.com/auth/compute";
const DISK: u32 = 30;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Google {
    pub project: Option<String>,
    pub zone: String,
    pub size: String,
    pub image: Option<String>,
    pub network: Option<String>,
    pub subnet: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub disk: Option<u32>,
}

pub(crate) fn problem(reply: &Reply) -> String {
    let json = reply.json();
    json["error"]["message"]
        .as_str()
        .or_else(|| json["error_description"].as_str())
        .map_or_else(|| reply.text(), str::to_owned)
}

pub(super) fn arm(size: &str) -> bool {
    let family = size.split('-').next().unwrap_or_default();
    family.len() >= 3 && family.ends_with('a') && family.chars().any(|c| c.is_ascii_digit())
}

pub(crate) async fn token(credentials: &Value, scope: &str) -> Result<String, String> {
    let body = form(&[
        ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
        ("assertion", &assertion(credentials, scope, innos::now())?),
    ]);
    let kind = [("content-type", "application/x-www-form-urlencoded".to_owned())];
    let reply = call(Method::POST, TOKEN, &kind, body.into_bytes()).await?;
    let token = reply.json()["access_token"].as_str().map(str::to_owned);
    token.ok_or_else(|| problem(&reply))
}

fn assertion(credentials: &Value, scope: &str, now: u64) -> Result<String, String> {
    let email = credentials["client_email"]
        .as_str()
        .ok_or("GOOGLE_CREDENTIALS isn't a service account key.")?;
    let pem = credentials["private_key"]
        .as_str()
        .ok_or("GOOGLE_CREDENTIALS has no private key.")?;
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let claims = URL_SAFE_NO_PAD.encode(
        json!({
            "iss": email,
            "scope": scope,
            "aud": TOKEN,
            "iat": now,
            "exp": now + 3600,
        })
        .to_string(),
    );
    let signing = format!("{header}.{claims}");
    let key = match PrivateKeyDer::from_pem_slice(pem.as_bytes()) {
        Ok(PrivateKeyDer::Pkcs8(der)) => RsaKeyPair::from_pkcs8(der.secret_pkcs8_der()).ok(),
        _ => None,
    }
    .ok_or("GOOGLE_CREDENTIALS has a private key this server can't read.")?;
    let mut signature = vec![0; key.public_modulus_len()];
    key.sign(
        &RSA_PKCS1_SHA256,
        &SystemRandom::new(),
        signing.as_bytes(),
        &mut signature,
    )
    .map_err(|_| "Couldn't sign in to Google Cloud.")?;
    Ok(format!("{signing}.{}", URL_SAFE_NO_PAD.encode(signature)))
}

impl Google {
    fn region(&self) -> &str {
        self.zone
            .rsplit_once('-')
            .map_or(&self.zone, |(region, _)| region)
    }

    pub fn body(&self, name: &str, script: &str) -> Value {
        let image = self.image.clone().unwrap_or_else(|| {
            let family = if arm(&self.size) {
                "debian-12-arm64"
            } else {
                "debian-12"
            };
            format!("projects/debian-cloud/global/images/family/{family}")
        });
        let mut interface = json!({
            "accessConfigs": [{ "type": "ONE_TO_ONE_NAT", "name": "External NAT" }],
        });
        match (&self.network, &self.subnet) {
            (None, None) => interface["network"] = json!("global/networks/default"),
            (network, subnet) => {
                if let Some(network) = network {
                    interface["network"] = json!(if network.contains('/') {
                        network.clone()
                    } else {
                        format!("global/networks/{network}")
                    });
                }
                if let Some(subnet) = subnet {
                    interface["subnetwork"] = json!(if subnet.contains('/') {
                        subnet.clone()
                    } else {
                        format!("regions/{}/subnetworks/{subnet}", self.region())
                    });
                }
            }
        }
        json!({
            "name": name,
            "machineType": format!("zones/{}/machineTypes/{}", self.zone, self.size),
            "disks": [{
                "boot": true,
                "autoDelete": true,
                "initializeParams": {
                    "sourceImage": image,
                    "diskSizeGb": self.disk.unwrap_or(DISK).to_string(),
                },
            }],
            "networkInterfaces": [interface],
            "metadata": { "items": [{ "key": "startup-script", "value": script }] },
            "tags": { "items": self.tags },
            "labels": { "innos": "autoscaled" },
        })
    }

    pub(super) fn in_zone(zone: &str) -> Self {
        Self {
            project: None,
            zone: zone.to_owned(),
            size: String::new(),
            image: None,
            network: None,
            subnet: None,
            tags: Vec::new(),
            disk: None,
        }
    }

    pub(super) async fn sign_in(&self, keys: &Keys) -> Result<(String, String), String> {
        let credentials: Value = serde_json::from_str(keys.get("GOOGLE_CREDENTIALS")?)
            .map_err(|_| "GOOGLE_CREDENTIALS isn't a service account key.")?;
        let project = self
            .project
            .clone()
            .or_else(|| credentials["project_id"].as_str().map(str::to_owned))
            .filter(|p| plain(p))
            .ok_or("Set the Google Cloud project.")?;
        Ok((token(&credentials, SCOPE).await?, project))
    }

    fn instances(&self, project: &str) -> String {
        format!("{API}/projects/{project}/zones/{}/instances", self.zone)
    }

    pub(super) async fn create(&self, keys: &Keys, name: &str, script: &str) -> Result<(), String> {
        let (token, project) = self.sign_in(keys).await?;
        let body = serde_json::to_vec(&self.body(name, script)).map_err(|e| e.to_string())?;
        let reply = call(
            Method::POST,
            &self.instances(&project),
            &[
                ("authorization", format!("Bearer {token}")),
                ("content-type", "application/json".into()),
            ],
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
        let (token, project) = self.sign_in(keys).await?;
        let reply = call(
            Method::GET,
            &format!("{API}/projects/{project}/zones/{}/machineTypes/{}", self.zone, self.size),
            &[("authorization", format!("Bearer {token}"))],
            Vec::new(),
        )
        .await?;
        if !reply.status.is_success() {
            return Err(problem(&reply));
        }
        let size = reply.json();
        Ok(size["memoryMb"].as_u64().zip(size["guestCpus"].as_u64()))
    }

    pub(super) async fn delete(&self, keys: &Keys, name: &str) -> Result<(), String> {
        let (token, project) = self.sign_in(keys).await?;
        let reply = call(
            Method::DELETE,
            &format!("{}/{name}", self.instances(&project)),
            &[("authorization", format!("Bearer {token}"))],
            Vec::new(),
        )
        .await?;
        if reply.status.is_success() || reply.status == StatusCode::NOT_FOUND {
            Ok(())
        } else {
            Err(problem(&reply))
        }
    }
}

#[cfg(test)]
mod tests {
    use aws_lc_rs::{
        encoding::AsDer,
        signature::{self, KeyPair, UnparsedPublicKey},
    };

    use super::*;

    fn google(size: &str) -> Google {
        Google {
            project: None,
            zone: "us-central1-a".into(),
            size: size.into(),
            image: None,
            network: None,
            subnet: Some("apps".into()),
            tags: vec!["innos".into()],
            disk: None,
        }
    }

    #[test]
    fn builds_an_instance_with_a_startup_script() {
        let body = google("e2-standard-2").body("innos-abc", "#!/bin/sh");
        assert_eq!(
            body["machineType"],
            "zones/us-central1-a/machineTypes/e2-standard-2"
        );
        assert_eq!(
            body["disks"][0]["initializeParams"]["sourceImage"],
            "projects/debian-cloud/global/images/family/debian-12"
        );
        assert_eq!(
            body["networkInterfaces"][0]["subnetwork"],
            "regions/us-central1/subnetworks/apps"
        );
        assert_eq!(body["metadata"]["items"][0]["key"], "startup-script");
        let arm = google("c4a-standard-2").body("innos-abc", "");
        assert_eq!(
            arm["disks"][0]["initializeParams"]["sourceImage"],
            "projects/debian-cloud/global/images/family/debian-12-arm64"
        );
    }

    #[test]
    fn signs_its_sign_in_with_the_service_account_key() {
        let key = aws_lc_rs::rsa::KeyPair::generate(aws_lc_rs::rsa::KeySize::Rsa2048).unwrap();
        let der =
            aws_lc_rs::encoding::AsDer::<aws_lc_rs::encoding::Pkcs8V1Der>::as_der(&key).unwrap();
        let pem = format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            base64::engine::general_purpose::STANDARD.encode(der.as_ref())
        );
        let credentials =
            json!({ "client_email": "a@b.iam.gserviceaccount.com", "private_key": pem });
        let jwt = assertion(&credentials, SCOPE, 1000).unwrap();
        let (signed, signature) = jwt.rsplit_once('.').unwrap();
        let public = key.public_key().as_der().unwrap();
        UnparsedPublicKey::new(&signature::RSA_PKCS1_2048_8192_SHA256, public.as_ref())
            .verify(
                signed.as_bytes(),
                &URL_SAFE_NO_PAD.decode(signature).unwrap(),
            )
            .unwrap();
        let claims: Value = serde_json::from_slice(
            &URL_SAFE_NO_PAD
                .decode(signed.split('.').nth(1).unwrap())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(claims["exp"], 4600);
        assert_eq!(claims["aud"], TOKEN);
    }
}
