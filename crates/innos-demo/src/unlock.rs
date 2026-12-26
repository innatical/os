//! The real screen that unlocks the disk before the system starts, checking what's typed against made-up answers.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    Context, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent, Keystroke, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement, Render, RenderImage, ScrollEvent, Styled, Task, Window, div, img, px,
};
use image::{Frame, RgbaImage};
use innos_unlock::{
    keys::Key,
    paint::{Canvas, Fonts},
    view::{Action, Asking, View},
};

use crate::{fake::Fake, scene::Screen};

const PASSWORD: &str = "demo";
const CHECKING: Duration = Duration::from_millis(900);
const LEAVING: Duration = Duration::from_millis(1200);
const BLINK: Duration = Duration::from_millis(500);
const ROW: f32 = 39.;

pub struct Unlock {
    view: View,
    fake: Arc<Fake>,
    focus: FocusHandle,
    fonts: Fonts,
    backdrop: Option<Canvas>,
    picture: Option<Arc<RenderImage>>,
    started: Instant,
    typed: Instant,
    blink: Option<Task<()>>,
    frames: u32,
    scrolled: f32,
}

fn key_of(stroke: &Keystroke) -> Option<Key> {
    if stroke.modifiers.platform || stroke.modifiers.control {
        return (stroke.modifiers.control && stroke.key == "u").then_some(Key::Clear);
    }
    Some(match stroke.key.as_str() {
        "enter" => Key::Enter,
        "tab" if stroke.modifiers.shift => Key::BackTab,
        "tab" => Key::Tab,
        "escape" => Key::Escape,
        "backspace" => Key::Backspace,
        "delete" => Key::Delete,
        "left" => Key::Left,
        "right" => Key::Right,
        "up" => Key::Up,
        "down" => Key::Down,
        "home" => Key::Home,
        "end" => Key::End,
        "space" => Key::Char(' '),
        name => {
            let mut letters = stroke.key_char.as_deref().unwrap_or(name).chars();
            letters.next().filter(|c| letters.next().is_none() && !c.is_control()).map(Key::Char)?
        }
    })
}

/// What's wrong with it, or the screen that comes next.
fn check(asking: Asking, typed: &str) -> Result<Screen, &'static str> {
    let mut words: Vec<&str> = typed.split('-').collect();
    words.sort_unstable();
    words.dedup();
    match asking {
        Asking::Password if typed == PASSWORD => Ok(Screen::Home),
        Asking::Password => Err("That password didn't work."),
        Asking::Recovery if words.len() == 8 => Ok(Screen::RecoveryKey),
        Asking::Recovery => Err("That recovery key didn't work."),
    }
}

impl Unlock {
    pub fn new(password: bool, fake: Arc<Fake>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Self {
            view: View::new(password, "us"),
            fake,
            focus,
            fonts: Fonts::default(),
            backdrop: None,
            picture: None,
            started: Instant::now(),
            typed: Instant::now(),
            blink: None,
            frames: 0,
            scrolled: 0.,
        }
    }

    fn act(&mut self, action: Option<Action>, cx: &mut Context<Self>) {
        cx.notify();
        match action {
            Some(Action::Try(asking, typed)) => cx
                .spawn(async move |this, cx| {
                    cx.background_executor().timer(CHECKING).await;
                    let _ = this.update(cx, |this, cx| {
                        this.typed = Instant::now();
                        match check(asking, &typed) {
                            Ok(next) => this.leave("Starting…", next, cx),
                            Err(why) => this.view.wrong(why),
                        }
                        cx.notify();
                    });
                })
                .detach(),
            Some(Action::Restart | Action::ShutDown) => {
                let screen = self.fake.screen();
                self.go(screen, cx);
            }
            Some(Action::Layout(_)) | None => {}
        }
    }

    fn leave(&mut self, text: &'static str, next: Screen, cx: &mut Context<Self>) {
        self.view.leave(text);
        self.go(next, cx);
    }

    fn go(&self, next: Screen, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LEAVING).await;
            let _ = this.update(cx, |this, _| this.fake.go(next));
        })
        .detach();
    }

    fn draw(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<RgbaImage> {
        let (size, scale) = (window.viewport_size(), window.scale_factor());
        let [width, height] = [size.width, size.height].map(|side| (f32::from(side) * scale).round().max(1.) as u32);
        let fits = |canvas: &Canvas| (canvas.pixels.width(), canvas.pixels.height()) == (width, height);
        if !self.backdrop.as_ref().is_some_and(fits) {
            let mut backdrop = Canvas::new(width, height, scale)?;
            backdrop.backdrop();
            self.backdrop = Some(backdrop);
        }
        let mut canvas = Canvas::new(width, height, scale)?;
        canvas.start(self.backdrop.as_ref()?);
        self.frames += 1;
        let still = cx.reduce_motion();
        let time = if still { self.frames as f32 } else { self.started.elapsed().as_secs_f32() };
        let caret = still || (self.typed.elapsed().as_millis() / BLINK.as_millis()).is_multiple_of(2);
        self.view.paint(&mut canvas, &mut self.fonts, time, caret);
        let mut pixels = canvas.pixels.take();
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        RgbaImage::from_raw(width, height, pixels)
    }
}

impl Render for Unlock {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(image) = self.draw(window, cx) {
            let new = Arc::new(RenderImage::new(vec![Frame::new(image)]));
            if let Some(old) = self.picture.replace(new) {
                let _ = window.drop_image(old);
            }
        }
        self.blink = None;
        if self.view.moving() {
            window.request_animation_frame();
        } else if !cx.reduce_motion() {
            self.blink = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(BLINK / 2).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            }));
        }
        div()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                cx.stop_propagation();
                this.typed = Instant::now();
                let action = key_of(&event.keystroke).and_then(|key| this.view.key(key));
                this.act(action, cx);
            }))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                this.view.hover(event.position.x.into(), event.position.y.into());
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.view.press(event.position.x.into(), event.position.y.into());
                    cx.notify();
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, _, cx| {
                    let action = this.view.release(event.position.x.into(), event.position.y.into());
                    this.act(action, cx);
                }),
            )
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                this.scrolled -= f32::from(event.delta.pixel_delta(px(ROW)).y) / ROW;
                let rows = this.scrolled.trunc();
                this.scrolled -= rows;
                this.view.scroll(rows as i32);
                cx.notify();
            }))
            .children(self.picture.clone().map(|picture| img(picture).size_full()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_and_keys_can_work_or_fail() {
        assert_eq!(check(Asking::Password, "demo"), Ok(Screen::Home));
        assert!(check(Asking::Password, "nope").is_err());
        assert_eq!(check(Asking::Recovery, crate::fake::RECOVERY_KEY), Ok(Screen::RecoveryKey));
        assert!(check(Asking::Recovery, &["candle"; 8].join("-")).is_err());
    }

    #[test]
    fn the_screen_takes_every_word_of_the_new_key() {
        let mut view = View::new(false, "us");
        for letter in crate::fake::RECOVERY_KEY.chars() {
            view.key(key_of(&Keystroke { key: letter.to_string(), ..Default::default() }).unwrap());
        }
        assert_eq!(view.key(Key::Enter), Some(Action::Try(Asking::Recovery, crate::fake::RECOVERY_KEY.into())));
    }
}
