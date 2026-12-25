use std::{rc::Rc, sync::Arc};

use gpui::{
    AnyElement, App, ElementId, FontWeight, Image, InteractiveElement, IntoElement, KeyDownEvent,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, div, img,
    prelude::FluentBuilder, px,
};

use crate::{
    dock::{DockEvent, DockIcon, icon_element},
    theme::Theme,
    widgets::icon,
};

#[derive(Clone, Debug)]
pub struct ClipItem {
    pub id: u64,
    pub text: Option<SharedString>,
    pub image: Option<(u32, u32)>,
    /// The image itself, once it's been fetched.
    pub picture: Option<Arc<Image>>,
    pub pinned: bool,
    /// Milliseconds since the Unix epoch.
    pub copied: u64,
    pub app: Option<(SharedString, DockIcon)>,
}

impl PartialEq for ClipItem {
    fn eq(&self, other: &Self) -> bool {
        let same_picture = match (&self.picture, &other.picture) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        self.id == other.id
            && self.text == other.text
            && self.image == other.image
            && same_picture
            && self.pinned == other.pinned
            && self.copied == other.copied
            && self.app == other.app
    }
}

#[derive(Default)]
pub struct ClipPanel {
    pub query: String,
    pub active: usize,
}

pub const WIDTH: f32 = 544.0;
pub const HEIGHT: f32 = 480.0;
const APP_ICON: f32 = 20.0;

impl ClipPanel {
    pub fn reset(&mut self) {
        self.query.clear();
        self.active = 0;
    }

    pub fn found<'a>(&self, clips: &'a [ClipItem]) -> Vec<&'a ClipItem> {
        let query = self.query.trim().to_lowercase();
        let mut found: Vec<&ClipItem> = clips
            .iter()
            .filter(|clip| {
                query.is_empty()
                    || clip.text.as_ref().is_some_and(|t| t.to_lowercase().contains(&query))
                    || clip.app.as_ref().is_some_and(|(name, _)| name.to_lowercase().contains(&query))
            })
            .collect();
        found.sort_by_key(|clip| !clip.pinned);
        found
    }

    pub fn key(&mut self, event: &KeyDownEvent, clips: &[ClipItem]) -> Option<DockEvent> {
        let keystroke = &event.keystroke;
        let found = self.found(clips);
        let chosen = found.get(self.active).map(|clip| (clip.id, clip.pinned));
        let command = keystroke.modifiers.control || keystroke.modifiers.platform;
        match keystroke.key.as_str() {
            "escape" => return Some(DockEvent::CloseClipboard),
            "enter" => return chosen.map(|(id, _)| DockEvent::UseClip { id }),
            "delete" => return chosen.map(|(id, _)| DockEvent::RemoveClip { id }),
            "backspace" if command => return chosen.map(|(id, _)| DockEvent::RemoveClip { id }),
            "p" if command => return chosen.map(|(id, pinned)| DockEvent::PinClip { id, pinned: !pinned }),
            "backspace" => {
                self.query.pop();
                self.active = 0;
                return None;
            }
            "down" | "tab" if !found.is_empty() => {
                self.active = (self.active + 1).min(found.len() - 1);
                return None;
            }
            "up" => {
                self.active = self.active.saturating_sub(1);
                return None;
            }
            _ => {}
        }
        if let (false, false, Some(text)) =
            (command, keystroke.modifiers.alt, keystroke.key_char.as_ref())
        {
            if text.chars().all(|c| !c.is_control()) {
                self.query.push_str(text);
                self.active = 0;
            }
        }
        None
    }
}

fn ago(copied: u64) -> String {
    let now = web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let minutes = now.saturating_sub(copied) / 60_000;
    match minutes {
        0 => "Just now".into(),
        1..60 => format!("{minutes}m ago"),
        60..1440 => format!("{}h ago", minutes / 60),
        _ => crate::format::when(copied as i64),
    }
}

type On = Rc<dyn Fn(DockEvent, &mut Window, &mut App)>;
type Hover = Rc<dyn Fn(usize, &mut App)>;

pub struct Body<'a> {
    pub panel: &'a ClipPanel,
    pub clips: &'a [ClipItem],
    pub history: bool,
    pub on: On,
    pub hover: Hover,
}

fn small_button(id: ElementId, glyph: &'static str, on: bool, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    let hover = theme.hover;
    div()
        .id(id)
        .flex()
        .flex_none()
        .size(px(28.))
        .items_center()
        .justify_center()
        .rounded_full()
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .child(
            icon(glyph)
                .size(px(13.))
                .text_color(if on { theme.primary } else { theme.mist }),
        )
}

fn row(n: usize, clip: &ClipItem, active: bool, body: &Body, theme: &Theme, cx: &mut App) -> AnyElement {
    let id = clip.id;
    let content: AnyElement = match (&clip.text, clip.image) {
        (_, Some((w, h))) => {
            let thumb = match &clip.picture {
                Some(picture) => img(picture.clone())
                    .max_h(px(96.))
                    .max_w(px(280.))
                    .rounded_lg()
                    .into_any_element(),
                None => div()
                    .w(px(120.))
                    .h(px(72.))
                    .rounded_lg()
                    .bg(theme.foreground.alpha(0.06))
                    .into_any_element(),
            };
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(thumb)
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme.mist)
                        .child(format!("Image · {w} × {h}")),
                )
                .into_any_element()
        }
        (Some(text), None) => {
            let lines: String = text.lines().map(str::trim_end).filter(|l| !l.trim().is_empty()).take(3).collect::<Vec<_>>().join("\n");
            div()
                .text_size(px(14.))
                .line_height(px(20.))
                .max_h(px(60.))
                .overflow_hidden()
                .child(lines)
                .into_any_element()
        }
        (None, None) => div().into_any_element(),
    };
    let meta = div()
        .flex()
        .items_center()
        .gap_2()
        .text_size(px(12.))
        .text_color(theme.mist)
        .children(clip.app.as_ref().map(|(name, glyph)| {
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .child(icon_element(glyph, APP_ICON, theme, cx))
                .child(div().truncate().max_w(px(160.)).child(name.clone()))
        }))
        .child(ago(clip.copied));
    let (pin, remove, use_it) = (body.on.clone(), body.on.clone(), body.on.clone());
    let pinned = clip.pinned;
    let actions = div()
        .flex()
        .flex_none()
        .items_center()
        .when(!active && !pinned, |el| el.opacity(0.))
        .child(
            small_button(
                ElementId::NamedInteger("clip-pin".into(), id),
                if pinned { "solid-thumbtack" } else { "thumbtack" },
                pinned,
                theme,
            )
            .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    pin(DockEvent::PinClip { id, pinned: !pinned }, window, cx)
                }),
        )
        .when(active, |el| {
            el.child(
                small_button(ElementId::NamedInteger("clip-remove".into(), id), "xmark", false, theme).on_click(
                    move |_, window, cx| {
                        cx.stop_propagation();
                        remove(DockEvent::RemoveClip { id }, window, cx)
                    },
                ),
            )
        });
    let hover = body.hover.clone();
    div()
        .id(ElementId::NamedInteger("clip".into(), id))
        .flex()
        .items_start()
        .gap_3()
        .px_3()
        .py_2p5()
        .rounded_2xl()
        .cursor_pointer()
        .when(active, |el| el.bg(theme.raised))
        .on_hover(move |hovered, _, cx| {
            if *hovered {
                hover(n, cx);
            }
        })
        .on_click(move |_, window, cx| use_it(DockEvent::UseClip { id }, window, cx))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap_1p5()
                .child(content)
                .child(meta),
        )
        .child(actions)
        .into_any_element()
}

pub fn body(body: Body, theme: &Theme, cx: &mut App) -> AnyElement {
    let found = body.panel.found(body.clips);
    let typed = !body.panel.query.is_empty();
    let query = div()
        .flex()
        .flex_1()
        .min_w_0()
        .items_center()
        .gap_3()
        .text_size(px(14.))
        .text_color(if typed { theme.foreground } else { theme.mist })
        .child(icon("magnifying-glass").size(px(14.)).flex_none().text_color(theme.mist))
        .when(!typed, |el| el.child(div().mr(px(1.)).w(px(1.)).h(px(18.)).bg(theme.foreground)))
        .child(div().whitespace_nowrap().overflow_hidden().child(if typed {
            SharedString::from(body.panel.query.clone())
        } else {
            "Search your clipboard".into()
        }))
        .when(typed, |el| el.child(div().ml(px(1.)).w(px(1.)).h(px(18.)).bg(theme.foreground)));
    let any_unpinned = body.clips.iter().any(|c| !c.pinned);
    let clear = body.on.clone();
    let hover = theme.hover;
    let header = div()
        .flex()
        .items_center()
        .gap_3()
        .px_6()
        .pt_5()
        .pb_3()
        .child(query)
        .when(any_unpinned, |el| {
            el.child(
                div()
                    .id("clips-clear")
                    .flex_none()
                    .px_3()
                    .py_1()
                    .rounded_full()
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.mist)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(move |_, window, cx| clear(DockEvent::ClearClips, window, cx))
                    .child("Clear"),
            )
        });
    let mut list = div()
        .id("clips")
        .flex()
        .flex_col()
        .min_h_0()
        .overflow_y_scroll()
        .px_3()
        .pb_2();
    for (n, clip) in found.iter().enumerate() {
        list = list.child(row(n, clip, n == body.panel.active, &body, theme, cx));
    }
    if found.is_empty() {
        let (glyph, text) = match (body.history, body.clips.is_empty()) {
            (false, true) => ("eye-slash", "Clipboard history is off. Turn it on in Settings, under Keyboard."),
            (_, true) => ("copy", "Things you copy show up here."),
            _ => ("magnifying-glass", "Nothing you've copied matches."),
        };
        list = list.child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap_3()
                .py_10()
                .px_6()
                .text_size(px(14.))
                .text_color(theme.mist)
                .child(icon(glyph).size(px(22.)).text_color(theme.mist))
                .child(text),
        );
    }
    let paste = crate::copy_shortcut("V");
    let pin = crate::shortcut("P");
    let footer = div()
        .flex()
        .gap_4()
        .px_6()
        .py_3()
        .border_t_1()
        .border_color(theme.foreground.alpha(0.06))
        .text_size(px(12.))
        .text_color(theme.mist)
        .child(format!("Enter copies it, then paste with {paste}"))
        .child(div().flex_1())
        .child(format!("{pin} pins"));
    div()
        .flex()
        .flex_col()
        .min_h_0()
        .child(header)
        .child(list)
        .child(footer)
        .into_any_element()
}
