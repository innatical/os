//! The desktop portal's settings, for apps that follow the accent and dark mode.

use std::collections::HashMap;

use innos_desktop_protocol::PortalState;
use tokio::sync::watch;
use zbus::{Variant, interface, object_server::SignalEmitter};

const APPEARANCE: &str = "org.freedesktop.appearance";
const COLOR_SCHEME: &str = "color-scheme";
const ACCENT_COLOR: &str = "accent-color";
const NO_PREFERENCE: u32 = 0;
const PREFER_DARK: u32 = 1;

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.portal.Error")]
enum SettingsError {
    #[zbus(error)]
    ZBus(zbus::Error),
    NotFound(String),
}

pub struct Settings {
    state: watch::Receiver<PortalState>,
}

impl Settings {
    pub fn new(state: watch::Receiver<PortalState>) -> Self {
        Self { state }
    }
}

fn appearance(state: &PortalState) -> HashMap<&'static str, Variant<'static>> {
    let mut found = HashMap::new();
    let Some(look) = &state.look else {
        return found;
    };
    let scheme = if look.dark {
        PREFER_DARK
    } else {
        NO_PREFERENCE
    };
    found.insert(COLOR_SCHEME, Variant::from(scheme));
    if let Some(color) = look.color {
        let [r, g, b] = color.map(|c| f64::from(c.clamp(0.0, 1.0)));
        found.insert(ACCENT_COLOR, Variant::from((r, g, b)));
    }
    found
}

fn wanted(namespaces: &[String]) -> bool {
    namespaces.is_empty()
        || namespaces.iter().any(|name| match name.strip_suffix('*') {
            Some(prefix) => APPEARANCE.starts_with(prefix),
            None => name.is_empty() || name == APPEARANCE,
        })
}

#[interface(name = "org.freedesktop.impl.portal.Settings")]
impl Settings {
    async fn read_all(
        &self,
        namespaces: Vec<String>,
    ) -> HashMap<&'static str, HashMap<&'static str, Variant<'static>>> {
        let found = appearance(&self.state.borrow());
        if found.is_empty() || !wanted(&namespaces) {
            return HashMap::new();
        }
        HashMap::from([(APPEARANCE, found)])
    }

    async fn read(&self, namespace: &str, key: &str) -> Result<Variant<'static>, SettingsError> {
        Some(namespace)
            .filter(|name| *name == APPEARANCE)
            .and_then(|_| appearance(&self.state.borrow()).remove(key))
            .ok_or_else(|| SettingsError::NotFound("there's no such setting".into()))
    }

    #[zbus(signal)]
    async fn setting_changed(
        emitter: &SignalEmitter<'_>,
        namespace: &str,
        key: &str,
        value: Variant<'_>,
    ) -> zbus::Result<()>;

    #[zbus(property(emits_changed_signal = "const"), name = "version")]
    async fn version(&self) -> u32 {
        1
    }
}

pub async fn changed(
    emitter: &SignalEmitter<'_>,
    before: &PortalState,
    now: &PortalState,
) -> zbus::Result<()> {
    let before = appearance(before);
    for (key, value) in appearance(now) {
        if before.get(key) != Some(&value) {
            Settings::setting_changed(emitter, APPEARANCE, key, value).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use innos_desktop_protocol::Look;

    use super::*;

    #[test]
    fn says_nothing_before_the_desktop_has_a_look() {
        assert!(appearance(&PortalState::default()).is_empty());
    }

    #[test]
    fn gives_the_accent_and_dark_mode() {
        let look = Look {
            accent: "ember".into(),
            dark: true,
            color: Some([1.0, 0.5, 0.0]),
            icons: Default::default(),
        };
        let found = appearance(&PortalState {
            look: Some(look),
            hdr: false,
        });
        assert_eq!(found[COLOR_SCHEME], Variant::from(PREFER_DARK));
        assert_eq!(found[ACCENT_COLOR], Variant::from((1.0, 0.5, 0.0)));
    }

    #[test]
    fn matches_namespaces() {
        let names = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        assert!(wanted(&[]));
        assert!(wanted(&names(&[""])));
        assert!(wanted(&names(&["org.gnome.*", "org.freedesktop.*"])));
        assert!(wanted(&names(&[APPEARANCE])));
        assert!(!wanted(&names(&["org.gnome.desktop.interface"])));
    }
}
