use gpui::{
    AnyElement, Context, IntoElement, ParentElement, Render, SharedString, Styled, Window, div, px,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::kit::{ask, card, line, named};
use crate::{
    parts::{pending, problem},
    select::Select,
    theme::Theme,
    widgets::icon,
};

const KINDS: [(&str, &str, &str); 8] = [
    ("browser", "Web browser", "browser"),
    ("mail", "Email", "envelope"),
    ("files", "Files", "folder"),
    ("text", "Text", "file-lines"),
    ("image", "Images", "image"),
    ("video", "Videos", "film"),
    ("music", "Music", "music"),
    ("pdf", "PDFs", "file-pdf"),
];

#[derive(Deserialize, Clone)]
struct Choice {
    id: String,
    name: String,
}

#[derive(Deserialize, Clone)]
struct Kind {
    kind: String,
    current: Option<String>,
    #[serde(default)]
    choices: Vec<Choice>,
}

pub struct Defaults {
    state: Option<Result<Vec<Kind>, String>>,
    open: Option<String>,
}

impl Defaults {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            state: None,
            open: None,
        };
        this.refresh(cx);
        this
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        ask(
            json!({ "type": "default_apps" }),
            cx,
            |this: &mut Self, state, _| this.state = Some(state),
        );
    }

    fn pick(&mut self, kind: String, id: String, cx: &mut Context<Self>) {
        self.open = None;
        if let Some(Ok(kinds)) = &mut self.state {
            if let Some(k) = kinds.iter_mut().find(|k| k.kind == kind) {
                k.current = Some(id.clone());
            }
        }
        ask(
            json!({ "type": "set_default_app", "kind": kind, "id": id }),
            cx,
            |this: &mut Self, result: Result<Value, String>, cx| match result {
                Ok(_) => this.refresh(cx),
                Err(error) => this.state = Some(Err(error)),
            },
        );
    }

    fn picker(&self, kind: &Kind, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if kind.choices.is_empty() {
            return div()
                .text_size(px(14.))
                .text_color(theme.mist)
                .child("No apps for this yet")
                .into_any_element();
        }
        let mut options: Vec<(SharedString, SharedString)> = kind
            .choices
            .iter()
            .map(|c| {
                (
                    SharedString::from(c.id.clone()),
                    SharedString::from(c.name.clone()),
                )
            })
            .collect();
        let current = kind
            .current
            .clone()
            .filter(|c| kind.choices.iter().any(|choice| &choice.id == c));
        if current.is_none() {
            options.insert(
                0,
                (SharedString::default(), SharedString::from("Choose an app")),
            );
        }
        let mut select = Select::new(
            SharedString::from(format!("default-{}", kind.kind)),
            options,
            current.unwrap_or_default(),
        );
        select.open = self.open.as_deref() == Some(kind.kind.as_str());
        select.width = 240.;
        select.height = 36.;
        let (toggle, pick) = (cx.entity().downgrade(), cx.entity().downgrade());
        let (toggle_kind, pick_kind) = (kind.kind.clone(), kind.kind.clone());
        select.render(
            theme,
            move |open, _, cx| {
                let kind = toggle_kind.clone();
                let _ = toggle.update(cx, |this, cx| {
                    this.open = open.then_some(kind);
                    cx.notify();
                });
            },
            move |id, _, cx| {
                if id.is_empty() {
                    return;
                }
                let kind = pick_kind.clone();
                let _ = pick.update(cx, |this, cx| this.pick(kind, id.to_string(), cx));
            },
        )
    }
}

impl Render for Defaults {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let kinds = match &self.state {
            None => return pending("defaults-loading", "Looking at your apps…", &theme),
            Some(Err(error)) => return problem(error.clone(), &theme).into_any_element(),
            Some(Ok(kinds)) => kinds.clone(),
        };
        let mut rows = Vec::new();
        for (key, title, glyph) in KINDS {
            if let Some(kind) = kinds.iter().find(|k| k.kind == key) {
                rows.push(
                    line()
                        .child(icon(glyph).size_4().flex_none().text_color(theme.mist))
                        .child(named(title, None, &theme))
                        .child(self.picker(kind, &theme, cx))
                        .into_any_element(),
                );
            }
        }
        card(rows, &theme).into_any_element()
    }
}
