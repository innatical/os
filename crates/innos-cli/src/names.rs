use anyhow::{Result, bail};

use crate::{
    backups::{Backups, Offsite},
    databases::Databases,
    deploy,
    server::Server,
    services::Services,
};

/// Turns `shop/api` into the name the cluster uses for it.
pub async fn meant<'a>(server: &Server, names: impl IntoIterator<Item = &'a mut String>) -> Result<()> {
    for name in names {
        if !name.contains('/') {
            continue;
        }
        match deploy::view(server).await?.meant(name) {
            Some(full) => *name = full,
            None => bail!("there's no {name} here. Write a project's service like shop/api"),
        }
    }
    Ok(())
}

impl Services {
    pub fn named(&mut self) -> Option<&mut String> {
        match self {
            Self::Show { service }
            | Self::Start { service }
            | Self::Stop { service }
            | Self::Restart { service, .. }
            | Self::Update { service, .. }
            | Self::Set { service, .. }
            | Self::Domain { service, .. }
            | Self::Move { service, .. }
            | Self::Remove { service, .. } => Some(service),
            Self::List | Self::Store { .. } | Self::Install { .. } => None,
        }
    }
}

impl Backups {
    pub fn named(&mut self) -> Option<&mut String> {
        match self {
            Self::List { service } | Self::Offsite(Offsite::List { service } | Offsite::Restore { service, .. }) => {
                service.as_mut()
            }
            Self::Run { service } | Self::Restore { service, .. } | Self::Delete { service, .. } => Some(service),
            Self::Offsite(_) => None,
        }
    }
}

impl Databases {
    pub fn named(&mut self) -> Option<&mut String> {
        match self {
            Self::List => None,
            Self::Show { database }
            | Self::Query { database, .. }
            | Self::Tables { database, .. }
            | Self::Url { database }
            | Self::Rewind { database, .. }
            | Self::Switch { database, .. } => Some(database),
        }
    }
}
