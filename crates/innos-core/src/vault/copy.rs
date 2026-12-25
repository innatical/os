use std::collections::BTreeMap;

use base64::{Engine, engine::general_purpose::STANDARD};

use super::{Key, Vaults, bad, holder_context, hybrid};
use crate::error::Result;

/// A vault's key, sealed so this server can open it.
pub struct Wrap {
    pub vault: String,
    pub holder: String,
    pub sealed: Vec<u8>,
}

impl Vaults {
    /// The keys of the vaults servers can open by themselves. Vaults that only open when their owner signs in aren't here.
    pub async fn keys_to_copy(&self) -> Result<BTreeMap<String, String>> {
        let sealed = self.sealed_vaults().await?;
        let open = self.open.read().unwrap();
        let mine = open.iter().filter(|(id, _)| !sealed.contains(*id));
        Ok(mine.map(|(id, key)| (id.clone(), STANDARD.encode(key.0))).collect())
    }

    pub fn wrap_copied(&self, keys: &BTreeMap<String, String>) -> Result<Vec<Wrap>> {
        let me = self.keys()?;
        let holder = me.public.id();
        keys.iter()
            .map(|(vault, key)| {
                let key = STANDARD.decode(key).ok().and_then(|key| key.try_into().ok());
                let key = Key(key.ok_or(bad("invalid_sealed_key"))?);
                let sealed = hybrid::seal(&me.public, &key.0, &holder_context(vault, &holder))?;
                Ok(Wrap { vault: vault.clone(), holder: holder.clone(), sealed })
            })
            .collect()
    }

    /// Opens the vaults whose keys arrived some other way than through this server's own changes.
    pub async fn reopen(&self) -> Result<()> {
        self.unlock_shared().await?;
        self.nudge();
        Ok(())
    }
}
