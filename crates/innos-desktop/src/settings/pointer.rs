use innos_desktop_protocol::PointerSettings;
use smithay::{
    backend::{input::InputEvent, libinput::LibinputInputBackend},
    reexports::input::Device,
};

use super::PointerConfig;
use crate::state::State;

fn touchpad(device: &Device) -> bool {
    device.config_tap_finger_count() > 0
}

fn apply(device: &mut Device, config: &PointerConfig) {
    if device.config_accel_is_available() {
        let _ = device.config_accel_set_speed(config.speed);
    }
    if touchpad(device) {
        let _ = device.config_tap_set_enabled(config.tap);
        if device.config_scroll_has_natural_scroll() {
            let _ = device.config_scroll_set_natural_scroll_enabled(config.natural);
        }
    }
}

impl State {
    pub fn input_device(&mut self, event: &InputEvent<LibinputInputBackend>) {
        match event {
            InputEvent::DeviceAdded { device } => {
                let mut device = device.clone();
                apply(&mut device, &self.settings.config.pointer);
                self.settings.devices.push(device);
            }
            InputEvent::DeviceRemoved { device } => self.settings.devices.retain(|d| d != device),
            _ => return,
        }
        self.keyboards_changed();
    }

    pub fn pointer(&self) -> PointerSettings {
        let config = self.settings.config.pointer;
        PointerSettings {
            speed: config.speed,
            natural: config.natural,
            tap: config.tap,
            touchpad: self.settings.devices.iter().any(touchpad),
        }
    }

    pub fn set_pointer(&mut self, speed: Option<f64>, natural: Option<bool>, tap: Option<bool>) -> Result<(), String> {
        if speed.is_some_and(|s| !s.is_finite()) {
            return Err("that isn't a pointer speed".into());
        }
        let config = &mut self.settings.config.pointer;
        config.speed = speed.map_or(config.speed, |s| s.clamp(-1.0, 1.0));
        config.natural = natural.unwrap_or(config.natural);
        config.tap = tap.unwrap_or(config.tap);
        let config = *config;
        for device in &mut self.settings.devices {
            apply(device, &config);
        }
        self.settings.config.save();
        Ok(())
    }
}
