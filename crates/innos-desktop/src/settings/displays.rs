use innos_desktop_protocol::{Display, DisplayMode};
use smithay::{
    delegate_fractional_scale,
    output::{Mode, Output, Scale as OutputScale},
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Physical, Size},
    wayland::{
        compositor::{get_parent, with_states},
        fractional_scale::{FractionalScaleHandler, FractionalScaleManagerState, with_fractional_scale},
    },
};

use crate::state::State;

const BUILTIN: [&str; 3] = ["eDP", "LVDS", "DSI"];

pub fn init(state: &State) {
    FractionalScaleManagerState::new::<State>(&state.display);
}

pub fn logical_size(output: &Output) -> Option<Size<i32, Logical>> {
    let mode = output.current_mode()?;
    Some(mode.size.to_f64().to_logical(output.current_scale().fractional_scale()).to_i32_round())
}

pub fn output_scale(scale: f64) -> OutputScale {
    if scale.fract() == 0.0 { OutputScale::Integer(scale as i32) } else { OutputScale::Fractional(scale) }
}

pub fn valid_scale(scale: f64) -> bool {
    (1.0..=3.0).contains(&scale) && (scale * 4.0).fract() == 0.0
}

pub fn display_mode(mode: Mode) -> DisplayMode {
    DisplayMode { width: mode.size.w.max(0) as u32, height: mode.size.h.max(0) as u32, refresh: mode.refresh.max(0) as u32 }
}

pub fn sorted_modes(modes: impl IntoIterator<Item = DisplayMode>) -> Vec<DisplayMode> {
    let mut modes: Vec<DisplayMode> = modes.into_iter().collect();
    modes.sort_by_key(|m| std::cmp::Reverse((u64::from(m.width) * u64::from(m.height), m.width, m.refresh)));
    modes.dedup();
    modes
}

impl State {
    pub fn scale_for(&self, name: &str, size: Size<i32, Physical>, width_mm: Option<u32>) -> OutputScale {
        let saved = self.settings.config.displays.get(name).and_then(|d| d.scale).filter(|s| valid_scale(*s));
        match saved {
            Some(scale) if std::env::var_os("INNOS_DESKTOP_SCALE").is_none() => output_scale(scale),
            _ => crate::render::scale_for(size, width_mm),
        }
    }

    pub fn displays(&self) -> Vec<Display> {
        self.outputs
            .iter()
            .map(|output| {
                let current = output.current_mode().map(display_mode).unwrap_or(DisplayMode { width: 0, height: 0, refresh: 0 });
                let modes = match self.settings.modeset {
                    Some(_) => sorted_modes(output.modes().into_iter().map(display_mode)),
                    None => vec![current],
                };
                let properties = output.physical_properties();
                let known = |s: String| (!s.is_empty() && s != "Unknown").then_some(s);
                let name = output.name();
                Display {
                    builtin: BUILTIN.iter().any(|b| name.strip_prefix(b).is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))),
                    name,
                    make: known(properties.make),
                    model: known(properties.model),
                    width: current.width,
                    height: current.height,
                    refresh: current.refresh,
                    scale: output.current_scale().fractional_scale(),
                    modes,
                }
            })
            .collect()
    }

    pub fn set_display(&mut self, name: &str, mode: Option<DisplayMode>, scale: Option<f64>) -> Result<(), String> {
        let output = self.outputs.iter().find(|o| o.name() == name).cloned().ok_or("no such display")?;
        if scale.is_some_and(|s| !valid_scale(s)) {
            return Err("displays scale from 1x to 3x in quarter steps".into());
        }
        if let Some(wanted) = mode {
            if output.current_mode().map(display_mode) != Some(wanted) {
                let modeset = self.settings.modeset.as_mut().ok_or("this display's resolution can't be changed")?;
                let mode = modeset(&output, wanted)?;
                output.change_current_state(Some(mode), None, None, None);
                tracing::info!(name, ?mode, "display mode changed");
            }
        }
        if let Some(scale) = scale {
            output.change_current_state(None, None, Some(output_scale(scale)), None);
            tracing::info!(name, scale, "display scale changed");
        }
        self.arrange_outputs();
        let saved = self.settings.config.displays.entry(name.to_owned()).or_default();
        saved.mode = mode.or(saved.mode);
        saved.scale = scale.or(saved.scale);
        self.settings.config.save();
        Ok(())
    }

    pub fn arrange_outputs(&mut self) {
        let mut x = 0;
        for output in &self.outputs {
            output.change_current_state(None, None, None, Some((x, 0).into()));
            x += logical_size(output).map_or(0, |s| s.w);
        }
        if self.cursor_image.is_some() {
            let scale = self.outputs.iter().map(|o| o.current_scale().integer_scale()).max().unwrap_or(1);
            self.cursor_image = Some(crate::cursor::load(scale));
        }
        self.output_changed();
    }
}

impl FractionalScaleHandler for State {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        let scale = self.window_output(&root).map_or(1.0, |o| o.current_scale().fractional_scale());
        with_states(&surface, |states| with_fractional_scale(states, |fractional| fractional.set_preferred_scale(scale)));
    }
}

delegate_fractional_scale!(State);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_go_in_quarter_steps() {
        assert!(valid_scale(1.0) && valid_scale(1.25) && valid_scale(3.0));
        assert!(!valid_scale(0.75) && !valid_scale(1.1) && !valid_scale(3.25) && !valid_scale(f64::NAN));
    }

    #[test]
    fn modes_are_deduped_biggest_first() {
        let mode = |width, height, refresh| DisplayMode { width, height, refresh };
        let modes = sorted_modes([
            mode(1920, 1080, 60000),
            mode(3840, 2160, 30000),
            mode(1920, 1080, 144000),
            mode(1920, 1080, 60000),
            mode(3840, 2160, 60000),
        ]);
        assert_eq!(modes, [mode(3840, 2160, 60000), mode(3840, 2160, 30000), mode(1920, 1080, 144000), mode(1920, 1080, 60000)]);
    }
}
