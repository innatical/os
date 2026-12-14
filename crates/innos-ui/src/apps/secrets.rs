use std::{collections::HashMap, time::Duration};

use api::{ApiError, Secret, SecretSummary, SecretsStatus};
use gpui::{
    AnyElement, AppContext, ClipboardItem, Context, Entity, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Task,
    Window, div, prelude::FluentBuilder, px,
};

use crate::{
    MONO,
    apps::sidebar::{self, nav_item, split},
    color::Color,
    dialog,
    errors::error_text,
    format::day,
    parts::problem,
    place::pick,
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, icon, icon_button},
};

fn vault_kinds() -> [(&'static str, &'static str, &'static str, &'static str); 2] {
    let shared = if crate::place::desktop() {
        (
            "server",
            "This computer",
            "laptop",
            "Shared with every admin on this computer.",
        )
    } else {
        (
            "server",
            "Server",
            "server",
            "Shared with every admin. Apps on this server can use these.",
        )
    };
    [
        ("mine", "Personal", "user", "Only you can see these."),
        shared,
    ]
}

fn secret_text(error: &ApiError) -> SharedString {
    if error.code == "invalid_name" {
        "Give the secret a name without line breaks.".into()
    } else {
        error_text(error).into()
    }
}

fn protection(kind: &str) -> &'static str {
    match kind {
        "tpm" => pick(
            "Encrypted, and locked to this server's TPM.",
            "Encrypted, and locked to this computer's TPM.",
        ),
        "host" => pick(
            "Encrypted, but this server has no TPM, so the key is protected by the system only.",
            "Encrypted, but this computer has no TPM, so the key is protected by the system only.",
        ),
        _ => pick(
            "Encrypted, but the key is stored without protection on this server.",
            "Encrypted, but the key is stored without protection on this computer.",
        ),
    }
}

fn hint(text: impl Into<SharedString>, theme: &Theme) -> gpui::Div {
    div()
        .text_size(px(14.))
        .text_color(theme.mist)
        .child(text.into())
}

struct Editor {
    vault: &'static str,
    editing: Option<String>,
    name: Entity<TextInput>,
    value: Entity<TextInput>,
    note: Entity<TextInput>,
    loaded: bool,
    pending: bool,
    problem: Option<SharedString>,
}

impl Editor {
    fn new(vault: &'static str, editing: Option<String>, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| TextInput::new(cx).placeholder("Name"));
        let value = cx.new(|cx| TextInput::new(cx).placeholder("Secret").rows(3).mono());
        let note = cx.new(|cx| TextInput::new(cx).placeholder("Optional"));
        for field in [&name, &value, &note] {
            let this = cx.entity().downgrade();
            field.update(cx, |field, _| {
                field.on_change(move |_, cx| {
                    let _ = this.update(cx, |_, cx| cx.notify());
                })
            });
        }
        if let Some(id) = editing.clone() {
            let api = cx.global::<Session>().api.clone();
            cx.spawn(async move |this, cx| {
                let found = api.secret(vault, &id).await;
                let _ = this.update(cx, |this, cx| {
                    match found {
                        Ok(secret) => {
                            this.name.update(cx, |f, cx| f.set_value(secret.name, cx));
                            this.value.update(cx, |f, cx| f.set_value(secret.value, cx));
                            this.note.update(cx, |f, cx| f.set_value(secret.note, cx));
                            this.loaded = true;
                        }
                        Err(error) => this.problem = Some(secret_text(&error)),
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        let loaded = editing.is_none();
        Self {
            vault,
            editing,
            name,
            value,
            note,
            loaded,
            pending: false,
            problem: None,
        }
    }

    fn ready(&self, cx: &gpui::App) -> bool {
        self.loaded
            && !self.pending
            && !self.name.read(cx).value().trim().is_empty()
            && !self.value.read(cx).value().is_empty()
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if !self.ready(cx) {
            return;
        }
        let secret = Secret {
            name: self.name.read(cx).value().to_owned(),
            value: self.value.read(cx).value().to_owned(),
            note: self.note.read(cx).value().to_owned(),
        };
        let (api, vault, editing) = (
            cx.global::<Session>().api.clone(),
            self.vault,
            self.editing.clone(),
        );
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = match &editing {
                Some(id) => api.change_secret(vault, id, &secret).await,
                None => api.create_secret(vault, &secret).await,
            };
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match result {
                    Ok(_) => {
                        crate::data::refresh::<crate::data::SecretsStatus>(cx);
                        dialog::close(cx);
                    }
                    Err(error) => this.problem = Some(secret_text(&error)),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for Editor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let ready = self.ready(cx);
        let label = |text: &'static str| {
            div()
                .text_size(px(14.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.mist)
                .child(text)
        };
        dialog::card(576., &theme)
            .child(dialog::header(
                if self.editing.is_some() {
                    "Edit secret"
                } else {
                    "New secret"
                },
                match (self.vault == "server", crate::place::desktop()) {
                    (true, false) => "Apps can ask for it by name, like DB_PASSWORD.",
                    (true, true) => "Every admin on this computer can open it.",
                    (false, false) => "Only you can open it, on any of your servers.",
                    (false, true) => "Only you can open it.",
                },
                &theme,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .when(!self.loaded, |el| el.opacity(0.5))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(label("Name"))
                            .child(self.name.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(label("Secret"))
                            .child(self.value.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(label("Note"))
                            .child(self.note.clone()),
                    )
                    .children(self.problem.clone().map(|p| problem(p, &theme))),
            )
            .child(dialog::footer([
                button("cancel", "Cancel", Variant::Ghost, Size::Default, &theme)
                    .on_click(|_, _, cx| dialog::close(cx))
                    .into_any_element(),
                button(
                    "save",
                    if self.pending { "Saving…" } else { "Save" },
                    Variant::Primary,
                    Size::Default,
                    &theme,
                )
                .disabled(!ready)
                .when(ready, |el| {
                    el.on_click(cx.listener(|this, _, _, cx| this.save(cx)))
                })
                .into_any_element(),
            ]))
    }
}

#[derive(Default)]
struct Shown {
    value: Option<Result<String, SharedString>>,
}

pub struct Secrets {
    status: Entity<crate::data::Query<crate::data::SecretsStatus>>,
    open: &'static str,
    lists: HashMap<&'static str, Result<Vec<SecretSummary>, ApiError>>,
    shown: HashMap<String, Shown>,
    search: Entity<TextInput>,
    pending: bool,
    problem: Option<SharedString>,
    signed_in: bool,
    _watch: Task<()>,
}

impl Secrets {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let status = crate::data::query::<crate::data::SecretsStatus>(cx);
        crate::data::refresh::<crate::data::SecretsStatus>(cx);
        cx.observe(&status, |this, _, cx| {
            this.load(cx);
            this.check_signed_in(cx);
            cx.notify();
        })
        .detach();
        let search = cx.new(|cx| {
            TextInput::new(cx)
                .placeholder("Search")
                .leading("magnifying-glass")
        });
        let this = cx.entity().downgrade();
        search.update(cx, |field, _| {
            field.on_change(move |_, cx| {
                let _ = this.update(cx, |_, cx| cx.notify());
            })
        });
        let watch = cx.spawn(async move |this, cx| {
            loop {
                crate::poll::wait(Duration::from_secs(3), cx).await;
                let Ok(recovering) = this.update(cx, |this, cx| {
                    this.vaults(cx).iter().any(|v| v.recovering.is_some())
                }) else {
                    break;
                };
                if recovering {
                    let _ = this.update(cx, |_, cx| {
                        crate::data::refresh::<crate::data::SecretsStatus>(cx)
                    });
                }
            }
        });
        Self {
            status,
            open: "mine",
            lists: HashMap::new(),
            shown: HashMap::new(),
            search,
            pending: false,
            problem: None,
            signed_in: false,
            _watch: watch,
        }
    }

    fn check_signed_in(&mut self, cx: &mut Context<Self>) {
        if !crate::place::desktop() {
            return;
        }
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let Ok(view) = api.cloud_account().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.signed_in = view.account.is_some();
                cx.notify();
            });
        })
        .detach();
    }

    fn vaults(&self, cx: &gpui::App) -> Vec<api::VaultView> {
        self.status
            .read(cx)
            .data
            .as_ref()
            .map(|s: &SecretsStatus| s.vaults.clone())
            .unwrap_or_default()
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        for vault in self.vaults(cx) {
            if vault.exists && !vault.unlocked {
                continue;
            }
            let Some((which, ..)) = vault_kinds().into_iter().find(|(w, ..)| *w == vault.which)
            else {
                continue;
            };
            let which: &'static str = which;
            let api = api.clone();
            cx.spawn(async move |this, cx| {
                let list = api.secrets(which).await;
                let _ = this.update(cx, |this, cx| {
                    this.lists.insert(which, list);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn toggle(&mut self, id: String, cx: &mut Context<Self>) {
        if self.shown.remove(&id).is_some() {
            cx.notify();
            return;
        }
        self.shown.insert(id.clone(), Shown::default());
        let (api, vault) = (cx.global::<Session>().api.clone(), self.open);
        cx.spawn(async move |this, cx| {
            let found = api.secret(vault, &id).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(shown) = this.shown.get_mut(&id) {
                    shown.value = Some(found.map(|s| s.value).map_err(|e| secret_text(&e)));
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn delete(&mut self, id: String, cx: &mut Context<Self>) {
        let (api, vault) = (cx.global::<Session>().api.clone(), self.open);
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = api.delete_secret(vault, &id).await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                if let Err(error) = result {
                    this.problem = Some(secret_text(&error));
                }
                crate::data::refresh::<crate::data::SecretsStatus>(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn unlock(&mut self, cx: &mut Context<Self>) {
        let (api, vault) = (cx.global::<Session>().api.clone(), self.open);
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = api.unlock_vault(vault).await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match result {
                    Ok(found) => cx.open_url(&found.url),
                    Err(error) => this.problem = Some(secret_text(&error)),
                }
                crate::data::refresh::<crate::data::SecretsStatus>(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn edit(&self, editing: Option<String>, cx: &mut Context<Self>) {
        let vault = self.open;
        let view = cx.new(|cx| Editor::new(vault, editing, cx));
        dialog::show(view, cx);
    }

    fn locked(
        &self,
        recovering: Option<String>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cloud = if crate::place::desktop() {
            self.signed_in
        } else {
            crate::data::query::<crate::data::Status>(cx)
                .read(cx)
                .data
                .as_ref()
                .is_some_and(|s| s.cloud)
        };
        let mut card = div()
            .flex()
            .flex_col()
            .items_start()
            .gap_3()
            .px_5()
            .py_6()
            .rounded_2xl()
            .border_1()
            .border_dashed()
            .border_color(theme.border)
            .child(icon("lock").size_6().text_color(theme.mist))
            .child(div().font_weight(FontWeight::MEDIUM).child(pick(
                "These secrets are locked on this server",
                "These secrets are locked on this computer",
            )))
            .child(hint(
                pick(
                    "This server can't open its copy of the key, usually after a firmware, TPM or Secure Boot change. Another server in this cluster that still has them shares them automatically.",
                    "This computer can't open its copy of the key, usually after a firmware, TPM or Secure Boot change.",
                ),
                theme,
            ));
        if crate::place::desktop() && !cloud {
            card = card.child(hint(
                "To unlock them with your innatical account, sign in to it in Settings first.",
                theme,
            ));
        }
        if cloud {
            card = card.child(hint(
                pick(
                    "You can also unlock them with your innatical account. innatical Cloud only passes the key along, encrypted, and can't read it.",
                    "You can also unlock them with your innatical account. innatical only passes the key along, encrypted, and can't read it.",
                ),
                theme,
            ));
            card = match recovering {
                Some(url) => card.child(
                    div()
                        .flex()
                        .gap_1()
                        .text_size(px(14.))
                        .child("Waiting for you to approve in the page that opened.")
                        .child(
                            div()
                                .id("open-again")
                                .text_color(theme.primary)
                                .cursor_pointer()
                                .on_click(move |_, _, cx| cx.open_url(&url))
                                .child("Open it again"),
                        ),
                ),
                None => card.child(
                    button(
                        "unlock",
                        "Unlock with innatical",
                        Variant::Primary,
                        Size::Default,
                        theme,
                    )
                    .disabled(self.pending)
                    .when(!self.pending, |el| {
                        el.on_click(cx.listener(|this, _, _, cx| this.unlock(cx)))
                    }),
                ),
            };
        }
        card.children(self.problem.clone().map(|p| problem(p, theme)))
            .into_any_element()
    }

    fn row(
        &self,
        secret: &SecretSummary,
        first: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let shown = self.shown.get(&secret.id);
        let note = if secret.note.is_empty() {
            String::new()
        } else {
            format!("{} · ", secret.note)
        };
        let (toggle, edit, gone) = (secret.id.clone(), secret.id.clone(), secret.id.clone());
        let mut row = div()
            .flex()
            .flex_col()
            .gap_2()
            .px_4()
            .py_3()
            .when(!first, |el| {
                el.border_t_1().border_color(theme.foreground.alpha(0.1))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .truncate()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(secret.name.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(14.))
                                    .text_color(theme.mist)
                                    .child(format!("{note}Changed {}", day(secret.updated_at))),
                            ),
                    )
                    .child(
                        icon_button(
                            SharedString::from(format!("show-{}", secret.id)),
                            if shown.is_some() { "eye-slash" } else { "eye" },
                            theme,
                        )
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.toggle(toggle.clone(), cx)),
                        ),
                    )
                    .child(
                        button(
                            SharedString::from(format!("edit-{}", secret.id)),
                            "Edit",
                            Variant::Outline,
                            Size::Small,
                            theme,
                        )
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.edit(Some(edit.clone()), cx)),
                        ),
                    )
                    .child({
                        let this = cx.entity().downgrade();
                        dialog::confirm_button(
                            format!("delete-{}", secret.id),
                            "Delete",
                            format!("Delete {}?", secret.name),
                            pick(
                                "It's removed from every server in this cluster. This can't be undone.",
                                "This can't be undone.",
                            ),
                            self.pending,
                            theme,
                            move |cx| {
                                let id = gone.clone();
                                let _ = this.update(cx, |this, cx| this.delete(id, cx));
                            },
                        )
                    }),
            );
        match shown.and_then(|s| s.value.clone()) {
            Some(Ok(value)) => {
                let copy = value.clone();
                row = row.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .px_3()
                                .py_2()
                                .rounded_xl()
                                .border_1()
                                .border_color(theme.foreground.alpha(0.1))
                                .font_family(MONO)
                                .text_size(px(14.))
                                .child(value),
                        )
                        .child(
                            icon_button(
                                SharedString::from(format!("copy-{}", secret.id)),
                                "copy",
                                theme,
                            )
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                            }),
                        ),
                );
            }
            Some(Err(trouble)) => row = row.child(problem(trouble, theme)),
            None => {}
        }
        row.into_any_element()
    }

    fn vault(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(status) = self.status.read(cx).data.clone() else {
            return div()
                .children(
                    self.status
                        .read(cx)
                        .error
                        .as_ref()
                        .map(|e| problem(error_text(e), theme)),
                )
                .into_any_element();
        };
        let Some(view) = status.vaults.iter().find(|v| v.which == self.open).cloned() else {
            return div().into_any_element();
        };
        let kinds = vault_kinds();
        let (_, name, _, about) = kinds
            .into_iter()
            .find(|(w, ..)| *w == self.open)
            .unwrap_or(kinds[0]);
        let mut section = div().flex().flex_col().gap_5().child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(px(20.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(name),
                )
                .child(hint(about, theme)),
        );
        if view.exists && !view.unlocked {
            section = section.child(self.locked(view.recovering.clone(), theme, cx));
        } else {
            let needle = self.search.read(cx).value().trim().to_lowercase();
            section = section.child(
                div()
                    .flex()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(self.search.clone()))
                    .child(
                        button("new-secret", "", Variant::Primary, Size::Large, theme)
                            .child(icon("plus").size(px(14.)).text_color(Color::WHITE))
                            .child("New")
                            .on_click(cx.listener(|this, _, _, cx| this.edit(None, cx))),
                    ),
            );
            section = section.children(self.problem.clone().map(|p| problem(p, theme)));
            match self.lists.get(self.open) {
                Some(Ok(list)) => {
                    let shown: Vec<&SecretSummary> = list
                        .iter()
                        .filter(|s| {
                            needle.is_empty()
                                || s.name.to_lowercase().contains(&needle)
                                || s.note.to_lowercase().contains(&needle)
                        })
                        .collect();
                    if shown.is_empty() {
                        section = section.child(hint(
                            if needle.is_empty() { "No secrets yet. Add passwords, API keys or anything else you'd rather not write down." } else { "No secrets match." },
                            theme,
                        ));
                    } else {
                        let mut list = div()
                            .flex()
                            .flex_col()
                            .rounded_2xl()
                            .border_1()
                            .border_color(theme.foreground.alpha(0.1));
                        for (i, secret) in shown.into_iter().enumerate() {
                            list = list.child(self.row(secret, i == 0, theme, cx));
                        }
                        section = section.child(list);
                    }
                }
                Some(Err(error)) => section = section.child(problem(secret_text(error), theme)),
                None => {}
            }
        }
        section
            .children(status.protection.as_deref().map(|p| {
                div()
                    .text_size(px(12.))
                    .text_color(theme.mist)
                    .child(protection(p))
            }))
            .into_any_element()
    }
}

impl Render for Secrets {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let vaults = self.vaults(cx);
        let mut nav = Vec::new();
        for (which, name, glyph, _) in vault_kinds() {
            if !vaults.iter().any(|v| v.which == which) {
                continue;
            }
            nav.push(
                nav_item(cx.entity_id(), name, glyph, self.open == which, &theme, cx)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        sidebar::show(cx.entity_id(), name, cx);
                        this.open = which;
                        this.problem = None;
                        this.shown.clear();
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        let body = self.vault(&theme, cx);
        div()
            .flex()
            .flex_col()
            .flex_grow(1.)
            .child(split(cx.entity_id(), nav, body, &theme, cx))
    }
}
