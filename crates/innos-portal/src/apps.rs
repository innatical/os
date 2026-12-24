//! Opens links in confined apps. The desktop portal starts `innos-portal open <app> <link>`, which passes the
//! link on to the copy the compositor started.

use std::sync::Arc;

use zbus::{Connection, fdo, interface, message::Header, proxy};

use crate::{
    caller::{self, Caller},
    link::Link,
};

/// Not inside `/com/innatical/os`'s own object, which is all a confined app can reach.
pub const PATH: &str = "/com/innatical/os/apps";

pub struct Apps {
    pub link: Arc<Link>,
}

#[interface(name = "com.innatical.os.Apps")]
impl Apps {
    async fn open(
        &self,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
        app: &str,
        link: &str,
    ) -> fdo::Result<()> {
        let sender = header
            .sender()
            .ok_or_else(|| fdo::Error::AccessDenied("who's asking?".into()))?;
        if caller::identify(connection, sender.clone().into()).await? != Caller::Unknown {
            return Err(fdo::Error::AccessDenied(
                "apps open links through the desktop portal".into(),
            ));
        }
        let (app, link) = (app.to_owned(), link.to_owned());
        self.link.open(app, link).await.map_err(fdo::Error::Failed)
    }
}

#[proxy(
    interface = "com.innatical.os.Apps",
    default_service = "com.innatical.os",
    default_path = "/com/innatical/os/apps"
)]
trait Desktop {
    fn open(&self, app: &str, link: &str) -> zbus::Result<()>;
}

pub async fn open(app: &str, link: &str) -> zbus::Result<()> {
    let connection = Connection::session().await?;
    DesktopProxy::new(&connection).await?.open(app, link).await
}
