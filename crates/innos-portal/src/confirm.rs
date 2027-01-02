use std::sync::Arc;

use futures_util::StreamExt;
use zbus::{
    Connection,
    fdo::{self, DBusProxy},
    interface,
    message::Header,
};

use crate::{caller, link::Link};

/// Has the person prove that it's them. The app never gets the password.
pub struct Confirm {
    link: Arc<Link>,
}

impl Confirm {
    pub fn new(link: Arc<Link>) -> Self {
        Self { link }
    }
}

fn refused(error: String) -> fdo::Error {
    match error.as_str() {
        "busy" => fdo::Error::LimitsExceeded(
            "Another question is open, or the person just turned one down. Try again later.".into(),
        ),
        "locked" => fdo::Error::AccessDenied("The screen is locked.".into()),
        "give a reason" => fdo::Error::InvalidArgs("Give a reason the person can read.".into()),
        _ => {
            tracing::warn!(%error, "couldn't ask for the password");
            fdo::Error::Failed("The password can't be asked for right now.".into())
        }
    }
}

#[interface(name = "com.innatical.os.Confirm")]
impl Confirm {
    #[zbus(property(emits_changed_signal = "const"))]
    async fn version(&self) -> u32 {
        1
    }

    /// Answers once the person gave their password or cancelled. The question closes if the app leaves the bus.
    async fn ask(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
        reason: &str,
    ) -> fdo::Result<bool> {
        let sender = header
            .sender()
            .ok_or_else(|| fdo::Error::AccessDenied("Nobody is asking.".into()))?
            .to_owned();
        let bus = DBusProxy::new(connection).await?;
        let mut gone = bus
            .receive_name_owner_changed_with_args(&[(0, sender.as_str()), (2, "")])
            .await?;
        let app = caller::identify(connection, sender.into()).await?.id();
        tracing::info!(?app, "an app asks for the password");
        tokio::select! {
            answer = self.link.confirm(app, reason.to_owned()) => answer.map_err(refused),
            _ = gone.next() => Ok(false),
        }
    }
}
