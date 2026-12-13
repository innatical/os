use innos_desktop_protocol::{Event, Keys, Primary};
use smithay::reexports::input::DeviceCapability;

use crate::state::State;

const APPLE: u32 = 0x05ac;

impl State {
    pub fn keys(&self) -> Keys {
        let config = &self.settings.config;
        Keys {
            primary: config.keys.primary,
            clipboard_history: config.keys.clipboard_history,
            apple_keyboard: self.apple_keyboard(),
        }
    }

    fn apple_keyboard(&self) -> bool {
        self.settings.devices.iter().any(|d| d.id_vendor() == APPLE && d.has_capability(DeviceCapability::Keyboard))
    }

    /// A keyboard came or went, which can change how its Super key is labelled.
    pub fn keyboards_changed(&mut self) {
        let apple = self.apple_keyboard();
        if self.settings.apple_keyboard != apple {
            self.settings.apple_keyboard = apple;
            self.tell_keys();
        }
    }

    fn tell_keys(&mut self) {
        let event = Event::Keys(self.keys());
        self.bridge.event(&event);
        if let Some(native) = self.native_bridge.as_mut() {
            native.event(&event);
        }
    }

    /// Whether Command/Windows+A, C, V and X select all, copy, paste and cut, by reaching apps as Ctrl.
    pub fn copy_with_super(&self) -> bool {
        self.settings.config.keys.primary == Primary::Super
    }

    pub fn set_keys(&mut self, primary: Option<Primary>, clipboard_history: Option<bool>) -> Result<(), String> {
        let before = self.keys();
        let keys = &mut self.settings.config.keys;
        keys.primary = primary.unwrap_or(keys.primary);
        keys.clipboard_history = clipboard_history.unwrap_or(keys.clipboard_history);
        if !self.settings.config.keys.clipboard_history {
            self.forget_clips(false);
        }
        self.settings.config.save();
        if self.keys() != before {
            self.tell_keys();
        }
        Ok(())
    }
}
