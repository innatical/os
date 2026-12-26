use anyhow::{Context as _, Result};
use api::passwords::Entry;
use innos_seal::{Keys, b64, context, random, seal, seal_box};
use serde_json::{Value, json};

const PERSON: &str = "sam";
const VAULT: &str = "personal";

/// A personal vault sealed like a real one. Any password opens it.
pub struct Passwords {
    ring_key: String,
    keyring: Value,
    vaults: Value,
    items: Value,
}

impl Passwords {
    pub fn new(entries: &[Entry]) -> Result<Self> {
        Self::sealed(entries).ok().context("the demo's passwords can't be sealed")
    }

    fn sealed(entries: &[Entry]) -> innos_seal::Result<Self> {
        let keys = Keys::generate()?;
        let (ring_key, key): ([u8; 32], [u8; 32]) = (random()?, random()?);
        let ring = seal_box(&ring_key, &keys.to_bytes(), &context::ring(PERSON))?;
        let wrap = seal(&keys.public, &key, &context::wrap(VAULT, PERSON))?;
        let mut items = Vec::new();
        for (n, entry) in entries.iter().enumerate() {
            let id = n.to_string();
            let sealed = seal_box(&key, json!(entry).to_string().as_bytes(), &context::item(VAULT, &id))?;
            items.push(json!({ "id": id, "sealed": b64::encode(&sealed) }));
        }
        let keyring = json!({ "public": keys.public, "ring": b64::encode(&ring), "password": null, "cloud": null });
        Ok(Self {
            ring_key: b64::encode(&ring_key),
            keyring: json!({ "person": PERSON, "keyring": keyring, "linked": false }),
            vaults: json!([{
                "id": VAULT, "name": VAULT, "title": "Personal", "personal": true, "members": [PERSON], "wrap": b64::encode(&wrap),
                "rotate": false, "keyed": true, "people": [], "missing": [], "items": items.len(),
            }]),
            items: items.into(),
        })
    }

    pub fn open(&self) -> Value {
        json!({ "ring_key": self.ring_key })
    }

    pub fn read(&self, path: &str) -> Option<Value> {
        match path {
            "/keyring" => Some(self.keyring.clone()),
            "/locked" => Some(self.vaults.clone()),
            "/locked/personal/items" => Some(self.items.clone()),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use api::passwords::{KeyringView, LockedVault};

    use super::*;

    #[test]
    fn the_vault_is_one_the_interface_can_open() {
        let passwords = Passwords::new(&[Entry { title: "Studio Wi-Fi".into(), ..Entry::default() }]).unwrap();
        let view: KeyringView = serde_json::from_value(passwords.read("/keyring").unwrap()).unwrap();
        serde_json::from_value::<Vec<LockedVault>>(passwords.read("/locked").unwrap()).unwrap();
        let ring_key = b64::decode(passwords.open()["ring_key"].as_str().unwrap()).unwrap().try_into().unwrap();
        let ring = innos_seal::open_box(&ring_key, &view.keyring.unwrap().ring, &context::ring(PERSON)).unwrap();
        assert!(Keys::from_bytes(&ring).is_ok());
    }
}
