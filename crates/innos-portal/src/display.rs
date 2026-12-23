use innos_desktop_protocol::PortalState;
use tokio::sync::watch;
use zbus::{Connection, interface, object_server::SignalEmitter};

use crate::OS_PATH;

pub struct Display {
    state: watch::Receiver<PortalState>,
}

impl Display {
    pub fn new(state: watch::Receiver<PortalState>) -> Self {
        Self { state }
    }
}

#[interface(name = "com.innatical.os.Display")]
impl Display {
    #[zbus(property(emits_changed_signal = "const"))]
    async fn version(&self) -> u32 {
        1
    }

    #[zbus(property)]
    async fn hdr(&self) -> bool {
        self.state.borrow().hdr
    }
}

pub async fn changed(
    connection: &Connection,
    emitter: &SignalEmitter<'_>,
    before: &PortalState,
    now: &PortalState,
) -> zbus::Result<()> {
    if before.hdr == now.hdr {
        return Ok(());
    }
    let display = connection
        .object_server()
        .interface::<_, Display>(OS_PATH)
        .await?;
    display.get().await.hdr_changed(emitter).await
}
