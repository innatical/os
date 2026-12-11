use gpui::{
    AnyElement, Context, IntoElement, ParentElement, Render, SharedString, Styled, Window, div, px,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::kit::{ask, setting};
use crate::{
    parts::{pending, problem},
    select::Select,
    theme::Theme,
};

const KINDS: [(&str, &str); 8] = [
    ("browser", "Web browser"),
    ("mail", "Email"),
    ("files", "Files"),
    ("text", "Text"),
    ("image", "Images"),
    ("video", "Videos"),
    ("music", "Music"),
    ("pdf", "PDFs"),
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
        let mut list = div().flex().flex_col().gap_4().max_w(px(560.));
        for (key, title) in KINDS {
            if let Some(kind) = kinds.iter().find(|k| k.kind == key) {
                list = list.child(setting(title, None, self.picker(kind, &theme, cx), &theme));
            }
        }
        list.into_any_element()
    }
}
