use std::collections::BTreeMap;

use innos_desktop_protocol::{Placement, layout::settle};
use serde::{Deserialize, Serialize};
use smithay::output::Output;

use super::{edid::Names, logical_size};
use crate::state::State;

#[derive(Serialize, Deserialize, Default, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Arrangement {
    pub primary: String,
    pub screens: BTreeMap<String, (i32, i32)>,
}

struct Identity(String);

pub fn identity_of(connector: &str, names: Option<&Names>) -> String {
    match names {
        Some(Names { make: Some(make), model, serial: Some(serial) }) => {
            format!("{make} {} {serial}", model.as_deref().unwrap_or_default())
        }
        Some(Names { make: Some(make), model, serial: None }) => {
            format!("{make} {} on {connector}", model.as_deref().unwrap_or_default())
        }
        _ => connector.to_owned(),
    }
}

pub fn identify(output: &Output, id: String) {
    output.user_data().insert_if_missing(|| Identity(id));
}

pub fn identity(output: &Output) -> String {
    output.user_data().get::<Identity>().map_or_else(|| output.name(), |i| i.0.clone())
}

fn key(ids: &[String]) -> String {
    let mut ids = ids.to_vec();
    ids.sort();
    ids.join(" + ")
}

impl State {
    pub fn arrange_outputs(&mut self) {
        let ids: Vec<String> = self.outputs.iter().map(identity).collect();
        let key = key(&ids);
        let saved = self.settings.config.layouts.get(&key).cloned().unwrap_or_default();
        if let Some(primary) = ids.iter().position(|id| *id == saved.primary) {
            self.make_primary(primary);
        }
        let ids: Vec<String> = self.outputs.iter().map(identity).collect();
        let sizes: Vec<(i32, i32)> = self.outputs.iter().map(|o| logical_size(o).map_or((1, 1), |s| (s.w, s.h))).collect();
        let mut wanted = Vec::with_capacity(ids.len());
        let mut right = 0;
        for (id, size) in ids.iter().zip(&sizes) {
            let at = saved.screens.get(id).copied().unwrap_or((right, 0));
            right = right.max(at.0 + size.0);
            wanted.push(at);
        }
        let settled = settle(&sizes, &wanted);
        for (output, at) in self.outputs.iter().zip(&settled) {
            output.change_current_state(None, None, None, Some((*at).into()));
        }
        let screens = ids.iter().cloned().zip(settled).collect();
        self.settings.config.layouts.insert(key, Arrangement { primary: ids.first().cloned().unwrap_or_default(), screens });
        if self.cursor_image.is_some() {
            let scale = self.outputs.iter().map(|o| o.current_scale().integer_scale()).max().unwrap_or(1);
            self.cursor_image = Some(crate::cursor::load(scale));
        }
        self.output_changed();
    }

    pub fn set_layout(&mut self, primary: &str, screens: &[Placement]) -> Result<(), String> {
        let primary = self.outputs.iter().find(|o| o.name() == primary).ok_or("no such display")?;
        let mut arrangement = Arrangement { primary: identity(primary), screens: BTreeMap::new() };
        for placement in screens {
            let output = self.outputs.iter().find(|o| o.name() == placement.name).ok_or("no such display")?;
            arrangement.screens.insert(identity(output), (placement.x, placement.y));
        }
        let ids: Vec<String> = self.outputs.iter().map(identity).collect();
        let key = key(&ids);
        let before = self.settings.config.layouts.get(&key).cloned().unwrap_or_default();
        for (id, at) in before.screens {
            arrangement.screens.entry(id).or_insert(at);
        }
        self.settings.config.layouts.insert(key, arrangement);
        self.arrange_outputs();
        self.settings.config.save();
        Ok(())
    }

    /// Takes on the screens now plugged in, keeping windows on the screens they were on where those are still there.
    pub fn replug(&mut self, outputs: Vec<Output>) {
        let old = std::mem::take(&mut self.outputs);
        let mut new: Vec<Output> = old.iter().filter(|o| outputs.contains(o)).cloned().collect();
        new.extend(outputs.into_iter().filter(|o| !old.contains(o)));
        for native in &mut self.natives {
            native.screen = old.get(native.screen).and_then(|o| new.iter().position(|n| n == o)).unwrap_or(0);
        }
        self.outputs = new;
        self.arrange_outputs();
    }

    fn make_primary(&mut self, index: usize) {
        if index == 0 || index >= self.outputs.len() {
            return;
        }
        let output = self.outputs.remove(index);
        self.outputs.insert(0, output);
        for native in &mut self.natives {
            native.screen = match native.screen {
                s if s == index => 0,
                s if s < index => s + 1,
                s => s,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_screens_are_told_apart() {
        let names = |serial: Option<&str>| Names {
            make: Some("Dell".into()),
            model: Some("U2720Q".into()),
            serial: serial.map(Into::into),
        };
        let id = |connector: &str, names: Option<Names>| {
            let output = Output::new(connector.into(), smithay::output::PhysicalProperties {
                size: (0, 0).into(),
                subpixel: smithay::output::Subpixel::Unknown,
                make: String::new(),
                model: String::new(),
                serial_number: String::new(),
            });
            identify(&output, identity_of(connector, names.as_ref()));
            identity(&output)
        };
        assert_eq!(id("DP-1", Some(names(Some("A1")))), "Dell U2720Q A1");
        assert_eq!(id("DP-2", Some(names(Some("A1")))), "Dell U2720Q A1");
        assert_eq!(id("DP-1", Some(names(None))), "Dell U2720Q on DP-1");
        assert_eq!(id("HDMI-A-1", None), "HDMI-A-1");
    }
}
