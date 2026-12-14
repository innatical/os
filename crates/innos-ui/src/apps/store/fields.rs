use std::{
    collections::{BTreeMap, HashMap, HashSet},
    rc::Rc,
};

use api::{Setting, StoreService};
use gpui::{
    AnyElement, App, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};

use crate::{
    dialog,
    select::Select,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, icon, icon_button, switch},
};

pub type Values = BTreeMap<String, String>;

pub fn defaults(settings: &[Setting], have: &Values) -> Values {
    let mut values = Values::new();
    for s in settings {
        let value = have
            .get(&s.id)
            .cloned()
            .or_else(|| s.default.clone())
            .or_else(|| match s.kind.as_str() {
                "switch" => Some("false".into()),
                "choice" => s.choices.first().map(|c| c.value.clone()),
                _ => Some(String::new()),
            });
        if let Some(value) = value {
            values.insert(s.id.clone(), value);
        }
    }
    values
}

pub fn fits(setting: &Setting, value: &str) -> bool {
    if value.len() > 1000 || value.chars().any(|c| c.is_control()) {
        return false;
    }
    if value.is_empty() {
        return !setting.required;
    }
    match setting.kind.as_str() {
        "number" => value.parse::<i64>().is_ok_and(|n| {
            setting.min.is_none_or(|m| n >= m) && setting.max.is_none_or(|m| n <= m)
        }),
        "switch" => value == "true" || value == "false",
        "choice" => setting.choices.iter().any(|c| c.value == value),
        "url" => {
            (value.starts_with("http://") || value.starts_with("https://"))
                && !value.contains(char::is_whitespace)
        }
        "domain" => {
            value.contains('.')
                && value != "innatical.cloud"
                && !value.ends_with(".innatical.cloud")
                && value.split('.').all(|label| {
                    !label.is_empty()
                        && !label.starts_with('-')
                        && !label.ends_with('-')
                        && label
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                })
        }
        "email" => {
            value
                .split_once('@')
                .is_some_and(|(a, b)| !a.is_empty() && !b.is_empty())
                && !value.contains(char::is_whitespace)
        }
        _ => true,
    }
}

pub fn all_fit(settings: &[Setting], values: &Values) -> bool {
    settings
        .iter()
        .all(|s| fits(s, values.get(&s.id).map(String::as_str).unwrap_or("")))
}

pub fn to_ask(settings: &[Setting], have: &Values, installing: bool) -> Vec<Setting> {
    settings
        .iter()
        .filter(|s| {
            (s.required && s.default.is_none() && have.get(&s.id).is_none_or(|v| v.is_empty()))
                || (installing && s.once && !have.contains_key(&s.id))
        })
        .cloned()
        .collect()
}

fn typed(kind: &str) -> bool {
    !matches!(kind, "switch" | "choice")
}

pub struct Fields {
    app_name: String,
    settings: Vec<Setting>,
    values: Values,
    inputs: HashMap<String, Entity<TextInput>>,
    installed: bool,
    pub disabled: bool,
    menu: Option<String>,
    shown: HashSet<String>,
    on_change: Option<Rc<dyn Fn(&mut App)>>,
}

impl Fields {
    pub fn new(
        app_name: &str,
        settings: Vec<Setting>,
        values: Values,
        installed: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut inputs = HashMap::new();
        for s in settings.iter().filter(|s| typed(&s.kind)) {
            let value = values.get(&s.id).cloned().unwrap_or_default();
            let secret = s.kind == "password";
            let bare = s.kind == "number";
            let input = cx.new(|cx| {
                let input = TextInput::new(cx);
                let input = if secret { input.secret() } else { input };
                if bare { input.bare() } else { input }
            });
            input.update(cx, |input, cx| input.set_value(value, cx));
            let this = cx.entity().downgrade();
            let id = s.id.clone();
            let number = s.kind == "number";
            input.update(cx, |field, _| {
                field.on_change(move |_, cx| {
                    let id = id.clone();
                    let _ = this.update(cx, |this, cx| this.typed(&id, number, cx));
                })
            });
            inputs.insert(s.id.clone(), input);
        }
        Self {
            app_name: app_name.into(),
            settings,
            values,
            inputs,
            installed,
            disabled: false,
            menu: None,
            shown: HashSet::new(),
            on_change: None,
        }
    }

    pub fn on_change(&mut self, change: impl Fn(&mut App) + 'static) {
        self.on_change = Some(Rc::new(change));
    }

    pub fn values(&self) -> Values {
        self.values.clone()
    }

    pub fn reset(&mut self, values: Values, cx: &mut Context<Self>) {
        for (id, input) in &self.inputs {
            let value = values.get(id).cloned().unwrap_or_default();
            input.update(cx, |input, cx| input.set_value(value, cx));
        }
        self.values = values;
        cx.notify();
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        if let Some(change) = self.on_change.clone() {
            cx.defer(move |cx| change(cx));
        }
    }

    fn typed(&mut self, id: &str, number: bool, cx: &mut Context<Self>) {
        let Some(input) = self.inputs.get(id).cloned() else {
            return;
        };
        let mut value = input.read(cx).value().to_owned();
        if number {
            let clean: String = value
                .chars()
                .filter(|c| c.is_ascii_digit() || *c == '-')
                .collect();
            if clean != value {
                input.update(cx, |input, cx| input.set_value(clean.clone(), cx));
                value = clean;
            }
        }
        self.values.insert(id.to_owned(), value);
        self.changed(cx);
    }

    fn set(&mut self, id: &str, value: String, cx: &mut Context<Self>) {
        if let Some(input) = self.inputs.get(id) {
            let shown = value.clone();
            input.update(cx, |input, cx| input.set_value(shown, cx));
        }
        self.values.insert(id.to_owned(), value);
        self.changed(cx);
    }

    fn control(&self, s: &Setting, off: bool, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let value = self.values.get(&s.id).cloned().unwrap_or_default();
        let input = self.inputs.get(&s.id).cloned();
        match s.kind.as_str() {
            "number" => {
                let n: i64 = value.parse().unwrap_or(0);
                let step = if n.abs() >= 1000 {
                    100
                } else if n.abs() >= 100 {
                    10
                } else {
                    1
                };
                let clamp = {
                    let (min, max) = (s.min, s.max);
                    move |x: i64| x.max(min.unwrap_or(i64::MIN)).min(max.unwrap_or(i64::MAX))
                };
                let (less, more) = (s.min.is_some_and(|m| n <= m), s.max.is_some_and(|m| n >= m));
                let (down, up) = (s.id.clone(), s.id.clone());
                div()
                    .flex()
                    .items_center()
                    .h(px(44.))
                    .rounded_full()
                    .border_1()
                    .border_color(theme.border)
                    .child(
                        icon_button(SharedString::from(format!("less-{}", s.id)), "minus", theme)
                            .disabled(off || less)
                            .when(!off && !less, |el| {
                                el.on_click(cx.listener(move |this, _, _, cx| {
                                    this.set(&down, clamp(n - step).to_string(), cx)
                                }))
                            }),
                    )
                    .child(div().w(px(96.)).children(input))
                    .child(
                        icon_button(SharedString::from(format!("more-{}", s.id)), "plus", theme)
                            .disabled(off || more)
                            .when(!off && !more, |el| {
                                el.on_click(cx.listener(move |this, _, _, cx| {
                                    this.set(&up, clamp(n + step).to_string(), cx)
                                }))
                            }),
                    )
                    .into_any_element()
            }
            "choice" if s.choices.len() <= 3 => {
                let mut group = div()
                    .flex()
                    .h(px(44.))
                    .rounded_full()
                    .border_1()
                    .border_color(theme.border)
                    .overflow_hidden();
                for (i, choice) in s.choices.iter().enumerate() {
                    let on = choice.value == value;
                    let (id, pick) = (s.id.clone(), choice.value.clone());
                    group = group.child(
                        div()
                            .id(SharedString::from(format!("{}-{}", s.id, choice.value)))
                            .flex()
                            .items_center()
                            .px_4()
                            .text_size(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .when(i > 0, |el| el.border_l_1().border_color(theme.border))
                            .when(on, |el| el.bg(theme.raised))
                            .when(!off, |el| {
                                el.cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.set(&id, pick.clone(), cx)
                                    }))
                            })
                            .child(choice.label.clone()),
                    );
                }
                div().flex().child(group.disabled(off)).into_any_element()
            }
            "choice" => {
                let mut select = Select::new(
                    SharedString::from(format!("setting-{}", s.id)),
                    s.choices
                        .iter()
                        .map(|c| {
                            (
                                SharedString::from(c.value.clone()),
                                SharedString::from(c.label.clone()),
                            )
                        })
                        .collect(),
                    value,
                );
                select.open = self.menu.as_deref() == Some(s.id.as_str());
                select.width = 384.;
                select.disabled = off;
                let (toggle, pick) = (cx.entity().downgrade(), cx.entity().downgrade());
                let (id, chosen) = (s.id.clone(), s.id.clone());
                select.render(
                    theme,
                    move |open, _, cx| {
                        let id = id.clone();
                        let _ = toggle.update(cx, |this, cx| {
                            this.menu = open.then_some(id);
                            cx.notify();
                        });
                    },
                    move |value, _, cx| {
                        let id = chosen.clone();
                        let _ = pick.update(cx, |this, cx| this.set(&id, value.to_string(), cx));
                    },
                )
            }
            "password" => {
                let shown = self.shown.contains(&s.id);
                let id = s.id.clone();
                if let Some(input) = &input {
                    input.update(cx, |input, cx| input.set_secret(!shown, cx));
                }
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .max_w(px(384.))
                    .child(div().flex_1().children(input))
                    .child(
                        icon_button(
                            SharedString::from(format!("reveal-{}", s.id)),
                            if shown { "eye-slash" } else { "eye" },
                            theme,
                        )
                        .disabled(off)
                        .when(!off, |el| {
                            el.on_click(cx.listener(move |this, _, _, cx| {
                                if !this.shown.remove(&id) {
                                    this.shown.insert(id.clone());
                                }
                                cx.notify();
                            }))
                        }),
                    )
                    .into_any_element()
            }
            _ => div().max_w(px(384.)).children(input).into_any_element(),
        }
    }
}

impl Render for Fields {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let mut list = div().flex().flex_col();
        for (i, s) in self.settings.clone().iter().enumerate() {
            let fixed = self.installed && s.once;
            let off = self.disabled || fixed;
            if let Some(input) = self.inputs.get(&s.id) {
                input.update(cx, |input, cx| input.set_disabled(off, cx));
            }
            let label = div()
                .flex()
                .flex_col()
                .gap_1()
                .min_w_0()
                .flex_1()
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap_2()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(s.name.clone())
                        .when(!s.required, |el| {
                            el.child(
                                div()
                                    .text_size(px(14.))
                                    .font_weight(FontWeight::NORMAL)
                                    .text_color(theme.mist)
                                    .child("Optional"),
                            )
                        }),
                )
                .when(!s.description.is_empty(), |el| {
                    el.child(
                        div()
                            .text_size(px(14.))
                            .text_color(theme.mist)
                            .child(s.description.clone()),
                    )
                })
                .when(fixed, |el| {
                    el.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_size(px(14.))
                            .text_color(theme.mist)
                            .child(icon("lock").size_3().text_color(theme.mist))
                            .child(format!(
                                "Only used when {} was first set up.",
                                self.app_name
                            )),
                    )
                });
            let row = div().py_4().when(i > 0, |el| {
                el.border_t_1().border_color(theme.foreground.alpha(0.1))
            });
            let row = if s.kind == "switch" {
                let on = self.values.get(&s.id).is_some_and(|v| v == "true");
                let id = s.id.clone();
                row.flex().items_start().gap_6().child(label).child(
                    switch(
                        SharedString::from(format!("switch-{}", s.id)),
                        on,
                        off,
                        &theme,
                    )
                    .mt_1()
                    .when(!off, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            this.set(&id, if on { "false" } else { "true" }.into(), cx)
                        }))
                    }),
                )
            } else {
                let control = self.control(s, off, &theme, cx);
                row.flex()
                    .flex_col()
                    .gap_3()
                    .when(fixed, |el| el.opacity(0.6))
                    .child(label)
                    .child(control)
            };
            list = list.child(row);
        }
        list
    }
}

pub struct Setup {
    app_name: String,
    once: bool,
    action: String,
    fields: Entity<Fields>,
    settings: Vec<Setting>,
    on_confirm: Rc<dyn Fn(Values, &mut App)>,
}

impl Setup {
    pub fn new(
        app: &StoreService,
        settings: Vec<Setting>,
        initial: Values,
        action: String,
        on_confirm: impl Fn(Values, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        let fields = cx.new(|cx| Fields::new(&app.name, settings.clone(), initial, false, cx));
        let this = cx.entity().downgrade();
        fields.update(cx, |fields, _| {
            fields.on_change(move |cx| {
                let _ = this.update(cx, |_, cx| cx.notify());
            })
        });
        Self {
            app_name: app.name.clone(),
            once: settings.iter().any(|s| s.once),
            action,
            fields,
            settings,
            on_confirm: Rc::new(on_confirm),
        }
    }
}

impl Render for Setup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let values = self.fields.read(cx).values();
        let ready = all_fit(&self.settings, &values);
        dialog::card(576., &theme)
            .child(dialog::header(
                format!("Set up {}", self.app_name),
                if self.once {
                    "Some of these can only be set now. The rest can be changed later on its page in Services."
                } else {
                    "You can change these later on its page in Services."
                },
                &theme,
            ))
            .child(self.fields.clone())
            .child(dialog::footer([
                button("cancel", "Cancel", Variant::Outline, Size::Default, &theme).on_click(|_, _, cx| dialog::close(cx)).into_any_element(),
                button("confirm", self.action.clone(), Variant::Primary, Size::Default, &theme)
                    .disabled(!ready)
                    .when(ready, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            let confirm = this.on_confirm.clone();
                            let values = this.fields.read(cx).values();
                            dialog::close(cx);
                            confirm(values, cx);
                        }))
                    })
                    .into_any_element(),
            ]))
    }
}
