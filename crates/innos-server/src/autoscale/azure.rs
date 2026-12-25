use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
use base64::{Engine, engine::general_purpose::STANDARD};
use hyper::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Keys, Reply, call, form, plain};

pub(super) const API: &str = "https://management.azure.com";
pub(super) const VERSION: &str = "2024-07-01";
const USER: &str = "innos";
const DISK: u32 = 30;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Azure {
    pub subscription: String,
    pub resource_group: String,
    pub location: String,
    pub size: String,
    pub subnet: String,
    pub image: Option<String>,
    pub network_security_group: Option<String>,
    pub ssh_key: Option<String>,
    pub disk: Option<u32>,
}

pub(super) fn problem(reply: &Reply) -> String {
    let json = reply.json();
    json["error"]["message"]
        .as_str()
        .or_else(|| json["error_description"].as_str())
        .map_or_else(|| reply.text(), str::to_owned)
}

fn arm(size: &str) -> bool {
    let size = size.strip_prefix("Standard_").unwrap_or(size);
    let base = size.split('_').next().unwrap_or_default();
    let Some(at) = base.find(|c: char| c.is_ascii_digit()) else {
        return false;
    };
    base[at..]
        .trim_start_matches(|c: char| c.is_ascii_digit())
        .contains('p')
}

fn throwaway_key() -> Result<String, String> {
    let rng = aws_lc_rs::rand::SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).map_err(|_| "Couldn't make an ssh key.")?;
    let pair =
        Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).map_err(|_| "Couldn't make an ssh key.")?;
    let mut blob = Vec::new();
    for part in [b"ssh-ed25519".as_slice(), pair.public_key().as_ref()] {
        blob.extend_from_slice(&(part.len() as u32).to_be_bytes());
        blob.extend_from_slice(part);
    }
    Ok(format!("ssh-ed25519 {}", STANDARD.encode(blob)))
}

pub(crate) async fn token(tenant: &str, id: &str, secret: &str) -> Result<String, String> {
    let body = form(&[
        ("grant_type", "client_credentials"),
        ("client_id", id),
        ("client_secret", secret),
        ("scope", "https://management.azure.com/.default"),
    ]);
    let url = format!("https://login.microsoftonline.com/{tenant}/oauth2/v2.0/token");
    let kind = [("content-type", "application/x-www-form-urlencoded".to_owned())];
    let reply = call(Method::POST, &url, &kind, body.into_bytes()).await?;
    let token = reply.json()["access_token"].as_str().map(str::to_owned);
    token.ok_or_else(|| problem(&reply))
}

impl Azure {
    fn image(&self) -> Value {
        let urn = self.image.clone().unwrap_or_else(|| {
            if arm(&self.size) {
                "Debian:debian-12-arm64:12-arm64:latest".into()
            } else {
                "Debian:debian-12:12-gen2:latest".into()
            }
        });
        let parts: Vec<&str> = urn.split(':').collect();
        json!({
            "publisher": parts.first(),
            "offer": parts.get(1),
            "sku": parts.get(2),
            "version": parts.get(3),
        })
    }

    pub fn body(&self, name: &str, script: &str, key: &str) -> Value {
        let mut nic = json!({
            "name": format!("{name}-nic"),
            "properties": {
                "primary": true,
                "deleteOption": "Delete",
                "ipConfigurations": [{
                    "name": "ipconfig",
                    "properties": {
                        "subnet": { "id": self.subnet },
                        "publicIPAddressConfiguration": {
                            "name": format!("{name}-ip"),
                            "sku": { "name": "Standard" },
                            "properties": {
                                "deleteOption": "Delete",
                                "publicIPAllocationMethod": "Static",
                            },
                        },
                    },
                }],
            },
        });
        if let Some(group) = &self.network_security_group {
            nic["properties"]["networkSecurityGroup"] = json!({ "id": group });
        }
        json!({
            "location": self.location,
            "tags": { "innos": "autoscaled" },
            "properties": {
                "hardwareProfile": { "vmSize": self.size },
                "storageProfile": {
                    "imageReference": self.image(),
                    "osDisk": {
                        "createOption": "FromImage",
                        "deleteOption": "Delete",
                        "diskSizeGB": self.disk.unwrap_or(DISK),
                    },
                },
                "osProfile": {
                    "computerName": name,
                    "adminUsername": USER,
                    "customData": STANDARD.encode(script),
                    "linuxConfiguration": {
                        "disablePasswordAuthentication": true,
                        "ssh": {
                            "publicKeys": [{
                                "path": format!("/home/{USER}/.ssh/authorized_keys"),
                                "keyData": key,
                            }],
                        },
                    },
                },
                "networkProfile": {
                    "networkApiVersion": "2020-11-01",
                    "networkInterfaceConfigurations": [nic],
                },
            },
        })
    }

    async fn sign_in(&self, keys: &Keys) -> Result<String, String> {
        let tenant = keys.get("AZURE_TENANT_ID")?;
        if !plain(tenant) {
            return Err("AZURE_TENANT_ID isn't valid.".into());
        }
        token(tenant, keys.get("AZURE_CLIENT_ID")?, keys.get("AZURE_CLIENT_SECRET")?).await
    }

    fn machine(&self, name: &str) -> String {
        format!(
            "{API}/subscriptions/{}/resourceGroups/{}/providers/Microsoft.Compute/virtualMachines/{name}?api-version={VERSION}",
            self.subscription, self.resource_group
        )
    }

    pub(super) async fn create(&self, keys: &Keys, name: &str, script: &str) -> Result<(), String> {
        let token = self.sign_in(keys).await?;
        let key = match &self.ssh_key {
            Some(key) => key.clone(),
            None => throwaway_key()?,
        };
        let body = serde_json::to_vec(&self.body(name, script, &key)).map_err(|e| e.to_string())?;
        let reply = call(
            Method::PUT,
            &self.machine(name),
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
        let token = self.sign_in(keys).await?;
        let reply = call(
            Method::GET,
            &format!(
                "{API}/subscriptions/{}/providers/Microsoft.Compute/locations/{}/vmSizes?api-version={VERSION}",
                self.subscription, self.location
            ),
            &[("authorization", format!("Bearer {token}"))],
            Vec::new(),
        )
        .await?;
        if !reply.status.is_success() {
            return Err(problem(&reply));
        }
        Ok(reply.json()["value"].as_array().into_iter().flatten().find_map(|size| {
            let named = size["name"].as_str()?.eq_ignore_ascii_case(&self.size);
            named.then(|| Some((size["memoryInMB"].as_u64()?, size["numberOfCores"].as_u64()?)))?
        }))
    }

    pub(super) async fn delete(&self, keys: &Keys, name: &str) -> Result<(), String> {
        let token = self.sign_in(keys).await?;
        let reply = call(
            Method::DELETE,
            &self.machine(name),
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
    use super::*;

    fn azure(size: &str) -> Azure {
        Azure {
            subscription: "sub".into(),
            resource_group: "innos".into(),
            location: "eastus".into(),
            size: size.into(),
            subnet: "/subscriptions/sub/resourceGroups/innos/providers/Microsoft.Network/virtualNetworks/net/subnets/default".into(),
            image: None,
            network_security_group: None,
            ssh_key: None,
            disk: None,
        }
    }

    #[test]
    fn deletes_the_disk_nic_and_address_with_the_machine() {
        let body = azure("Standard_B2s").body("innos-abc", "#!/bin/sh", "ssh-ed25519 AAAA");
        let properties = &body["properties"];
        assert_eq!(
            properties["storageProfile"]["osDisk"]["deleteOption"],
            "Delete"
        );
        let nic = &properties["networkProfile"]["networkInterfaceConfigurations"][0];
        assert_eq!(nic["properties"]["deleteOption"], "Delete");
        assert_eq!(
            nic["properties"]["ipConfigurations"][0]["properties"]["publicIPAddressConfiguration"]
                ["properties"]["deleteOption"],
            "Delete"
        );
        assert_eq!(properties["osProfile"]["customData"], "IyEvYmluL3No");
        assert_eq!(
            properties["storageProfile"]["imageReference"]["offer"],
            "debian-12"
        );
    }

    #[test]
    fn picks_arm_images_for_arm_sizes() {
        assert!(arm("Standard_D2ps_v5"));
        assert!(arm("Standard_E4pds_v6"));
        assert!(!arm("Standard_D2s_v5"));
        assert!(!arm("Standard_B2s"));
        let body = azure("Standard_D2ps_v5").body("innos-abc", "", "k");
        assert_eq!(
            body["properties"]["storageProfile"]["imageReference"]["sku"],
            "12-arm64"
        );
    }

    #[test]
    fn makes_a_valid_throwaway_key() {
        let key = throwaway_key().unwrap();
        let blob = STANDARD
            .decode(key.strip_prefix("ssh-ed25519 ").unwrap())
            .unwrap();
        assert_eq!(blob.len(), 4 + 11 + 4 + 32);
    }
}
