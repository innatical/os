use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context as _, Result, bail};
use gpui::{
    AppContext, Entity, HeadlessAppContext, InputEvent, Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ScrollDelta, ScrollEvent, WindowId, point, px, size,
};

use crate::{
    compose::Still,
    fake::Fake,
    scene::{Scene, Screen, Step, setup},
    stage::Stage,
};

pub fn run(scene: &Scene, out: &Path) -> Result<()> {
    for at in &scene.sizes {
        let path = match scene.sizes.len() {
            1 => out.to_owned(),
            _ => numbered(out, *at),
        };
        take(scene, *at, &path)?;
        println!("{}", path.display());
    }
    Ok(())
}

fn numbered(out: &Path, (w, h): (f32, f32)) -> PathBuf {
    let stem = out.file_stem().map_or("desktop".into(), |s| s.to_string_lossy());
    out.with_file_name(format!("{stem}-{w}x{h}.png"))
}

struct Shot {
    cx: HeadlessAppContext,
    stage: Entity<Stage>,
    scale: f32,
    scaled: HashSet<WindowId>,
}

impl Shot {
    /// Draws until everything that was waiting on something else has settled.
    fn settle(&mut self) {
        for _ in 0..16 {
            self.cx.run_until_parked();
            for window in self.cx.update(|cx| cx.windows()) {
                if self.scaled.insert(window.window_id()) {
                    self.cx.simulate_window_scale_factor_change(window, self.scale);
                }
            }
            self.cx.advance_clock(Duration::from_millis(100));
            let stage = self.stage.clone();
            self.cx.update(|cx| stage.update(cx, |stage, cx| stage.tick(true, cx)));
            std::thread::sleep(Duration::from_millis(5));
        }
        self.cx.run_until_parked();
    }

    fn mouse(&mut self, event: impl InputEvent) {
        let (stage, event) = (self.stage.clone(), event.to_platform_input());
        self.cx.update(|cx| stage.update(cx, |stage, cx| stage.mouse(event, cx)));
        self.cx.run_until_parked();
    }

    fn press(&mut self, key: Keystroke) {
        let stage = self.stage.clone();
        self.cx.update(|cx| stage.update(cx, |stage, cx| stage.press(key, cx)));
        self.cx.run_until_parked();
    }

    fn act(&mut self, step: &Step) -> Result<()> {
        let modifiers = Modifiers::default();
        match step {
            Step::Click(x, y) | Step::RightClick(x, y) => {
                let button = if matches!(step, Step::Click(..)) { MouseButton::Left } else { MouseButton::Right };
                let position = point(px(*x), px(*y));
                self.mouse(MouseMoveEvent { position, modifiers, pressed_button: None });
                self.mouse(MouseDownEvent { position, modifiers, button, click_count: 1, first_mouse: false });
                self.mouse(MouseUpEvent { position, modifiers, button, click_count: 1 });
            }
            Step::Drag(from, to) => {
                let button = MouseButton::Left;
                let at = |t: f32| point(px(from.0 + (to.0 - from.0) * t), px(from.1 + (to.1 - from.1) * t));
                self.mouse(MouseMoveEvent { position: at(0.), modifiers, pressed_button: None });
                self.mouse(MouseDownEvent { position: at(0.), modifiers, button, click_count: 1, first_mouse: false });
                for step in 1..=4 {
                    self.mouse(MouseMoveEvent { position: at(step as f32 / 4.), modifiers, pressed_button: Some(button) });
                    self.settle();
                }
                self.mouse(MouseUpEvent { position: at(1.), modifiers, button, click_count: 1 });
            }
            Step::Scroll((x, y), down) => {
                let position = point(px(*x), px(*y));
                self.mouse(MouseMoveEvent { position, modifiers, pressed_button: None });
                self.mouse(ScrollEvent { position, delta: ScrollDelta::Pixels(point(px(0.), px(-down))), ..Default::default() });
            }
            Step::Press(keys) => {
                let os = self.cx.update(|cx| cx.platform_info().os);
                for key in keys.split_whitespace() {
                    self.press(Keystroke::parse_with_os(key, os).ok().with_context(|| format!("{key} isn't a key"))?);
                }
            }
            Step::Wait(seconds) => {
                // Rates are measured with the real clock, so some of the time has to really pass.
                for _ in 0..*seconds {
                    std::thread::sleep(Duration::from_millis(250));
                    self.cx.advance_clock(Duration::from_secs(1));
                    self.settle();
                }
            }
            Step::Type(text) => {
                for letter in text.chars().map(String::from) {
                    self.press(Keystroke { modifiers, key: letter.clone(), key_char: Some(letter) });
                }
            }
        }
        self.settle();
        Ok(())
    }

    fn picture(&mut self) -> Result<image::RgbaImage> {
        let stage = self.stage.clone();
        let (width, height) = self.cx.update(|cx| stage.read(cx).size);
        let window = self.cx.open_window(size(px(width), px(height)), |_, cx| cx.new(|_| Still::new(stage)))?;
        self.cx.simulate_window_scale_factor_change(window.into(), self.scale);
        self.cx.update_window(window.into(), |_, window, cx| {
            window.draw(cx).clear(cx);
            window.render_to_image()
        })?
    }
}

fn take(scene: &Scene, size: (f32, f32), path: &Path) -> Result<()> {
    let scene = &Scene { sizes: vec![size], ..scene.clone() };
    let fake = Fake::new(scene, true)?;
    let text = gpui_platform::current_platform(true).text_system();
    let mut cx = HeadlessAppContext::with_platform(text, Arc::new(ui::Assets), gpui_platform::current_headless_renderer);
    let stage = cx.update(|cx| {
        cx.set_reduce_motion(true);
        setup(scene, &fake, cx)?;
        anyhow::Ok(cx.new(|cx| Stage::new(scene, fake.clone(), true, cx)))
    })?;
    let mut shot = Shot { cx, stage: stage.clone(), scale: scene.scale, scaled: HashSet::new() };
    shot.settle();
    if !scene.apps.is_empty() {
        if scene.screen != Screen::Home {
            bail!("apps only open on the home screen");
        }
        if !shot.cx.update(|cx| stage.update(cx, |stage, cx| stage.arrange(&scene.apps, cx))) {
            bail!("the home screen didn't open");
        }
        shot.settle();
    }
    if scene.confirm {
        shot.cx.update(|cx| stage.update(cx, |stage, cx| stage.confirm(cx)));
    }
    if scene.ask {
        shot.cx.update(|cx| stage.update(cx, |stage, cx| stage.ask(cx)));
        shot.settle();
    }
    for step in &scene.steps {
        shot.act(step)?;
    }
    let picture = shot.picture()?;
    if let Some(problem) = shot.cx.update(|cx| stage.read(cx).problem.clone()) {
        bail!("{problem}");
    }
    if let Some(folder) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(folder)?;
    }
    picture.save(path).with_context(|| format!("couldn't save {}", path.display()))?;
    let missing = fake.missing();
    if !missing.is_empty() {
        eprintln!("no demo data for {}", missing.join(", "));
    }
    Ok(())
}
