use std::{collections::HashMap, time::Duration};

use api::{ApiError, Secret, SecretSummary, SecretsStatus, VaultPerson};
use gpui::{
    AnyElement, AnyView, App, AppContext, ClipboardItem, Context, DismissEvent, Entity, EventEmitter, Focusable,
    FontWeight, InteractiveElement, IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement,
    Styled, Subscription, Task, WeakEntity, Window, div, prelude::FluentBuilder, px,
};

use api::passwords::{Entry, Field, FieldKind, Kind, LockedVault};

use super::passwords::{KeyringPage, LockedPane, centered, form, gate};
use crate::{
    MONO,
    apps::sidebar::{self, nav_item, split},
    color::Color,
    dialog,
    errors::error_text,
    format::day,
    parts::problem,
    place::pick,
    select::Select,
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, checkbox, icon, icon_button},
};

fn vault_kinds() -> [(&'static str, &'static str, &'static str, &'static str); 1] {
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
            "Shared",
            "server",
            "Shared with every admin. Apps on this server can use these.",
        )
    };
    [shared]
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

/// Secrets, and the search field and New button for its window's bar.
pub fn open(cx: &mut App) -> (AnyView, AnyView) {
    let secrets = cx.new(Secrets::new);
    let bar = cx.new(|cx| {
        cx.observe(&secrets, |_, _, cx| cx.notify()).detach();
        Bar { secrets: secrets.clone() }
    });
    (secrets.into(), bar.into())
}

struct Bar {
    secrets: Entity<Secrets>,
}

impl Render for Bar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bar = self.secrets.update(cx, |secrets, cx| secrets.bar(window, cx));
        div().flex_1().min_w_0().child(bar)
    }
}

/// Which vault a new secret goes in, and the others it could.
pub struct Place {
    secrets: WeakEntity<Secrets>,
    vault: String,
    options: Vec<(SharedString, SharedString)>,
    keyring_locked: bool,
    pub open: bool,
}

impl Place {
    pub fn field(
        &self,
        theme: &Theme,
        toggle: impl Fn(bool, &mut Window, &mut App) + 'static,
        pick: impl Fn(SharedString, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let mut select = Select::new("vault", self.options.clone(), self.vault.clone());
        select.open = self.open;
        select.width = 240.;
        div()
            .flex()
            .flex_col()
            .items_start()
            .gap(px(6.))
            .child(hint("Vault", theme).font_weight(FontWeight::MEDIUM))
            .child(select.render(theme, toggle, pick))
            .when(self.keyring_locked, |el| {
                el.child(hint("Your keyring is locked, so Personal and other locked vaults aren't listed.", theme))
            })
            .into_any_element()
    }

    /// Starts over in another vault with what's been typed. The task ends with what went wrong, if anything did.
    pub fn move_to(&self, vault: &str, draft: Entry, cx: &mut App) -> Task<Result<(), SharedString>> {
        if vault == self.vault {
            return Task::ready(Ok(()));
        }
        self.secrets
            .update(cx, |secrets, cx| secrets.compose(vault.to_owned(), Some(draft), cx))
            .unwrap_or_else(|_| Task::ready(Ok(())))
    }

    /// Shows the vault the secret was saved in.
    pub fn saved(&self, cx: &mut App) {
        let _ = self.secrets.update(cx, |secrets, cx| {
            if secrets.open != self.vault {
                let name = self.options.iter().find(|(v, _)| *v == self.vault).map(|(_, name)| name.clone());
                sidebar::show(cx.entity_id(), name.unwrap_or_default(), cx);
                secrets.select(self.vault.clone(), cx);
            }
        });
    }
}

/// The part of an entry that a plain secret keeps as its value.
fn main_value(entry: &Entry) -> String {
    entry.fields.iter().find(|f| f.kind == FieldKind::Hidden).map(|f| f.value.clone()).unwrap_or_default()
}

fn set_main_value(entry: &mut Entry, value: String) {
    if let Some(field) = entry.fields.iter_mut().find(|f| f.kind == FieldKind::Hidden) {
        field.value = value;
    } else if !value.is_empty() {
        entry.fields.push(Field { key: "custom-secret".into(), label: "Secret".into(), value, kind: FieldKind::Hidden });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_survives_changing_vaults() {
        for kind in Kind::ALL {
            let mut entry = Entry::new(kind);
            set_main_value(&mut entry, "hunter2".into());
            assert_eq!(main_value(&entry), "hunter2");
            set_main_value(&mut entry, "changed".into());
            assert_eq!(main_value(&entry), "changed");
        }
        let mut note = Entry::new(Kind::Note);
        set_main_value(&mut note, String::new());
        assert!(note.fields.is_empty());
    }
}

struct Editor {
    vault: String,
    title: Option<String>,
    editing: Option<String>,
    place: Option<Place>,
    draft: Entry,
    moving: Option<Task<()>>,
    name: Entity<TextInput>,
    value: Entity<TextInput>,
    note: Entity<TextInput>,
    loaded: bool,
    pending: bool,
    problem: Option<SharedString>,
}

impl Editor {
    fn new(vault: String, title: Option<String>, editing: Option<String>, cx: &mut Context<Self>) -> Self {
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
            let vault = vault.clone();
            cx.spawn(async move |this, cx| {
                let found = api.secret(&vault, &id).await;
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
            title,
            editing,
            place: None,
            draft: Entry::new(Kind::Login),
            moving: None,
            name,
            value,
            note,
            loaded,
            pending: false,
            problem: None,
        }
    }

    fn placed(mut self, place: Place, draft: Option<Entry>, cx: &mut Context<Self>) -> Self {
        self.place = Some(place);
        if let Some(draft) = draft {
            self.name.update(cx, |f, cx| f.set_value(draft.title.clone(), cx));
            self.value.update(cx, |f, cx| f.set_value(main_value(&draft), cx));
            self.note.update(cx, |f, cx| f.set_value(draft.notes.clone(), cx));
            self.draft = draft;
        }
        self
    }

    fn move_to(&mut self, vault: SharedString, cx: &mut Context<Self>) {
        let Some(place) = self.place.as_ref().filter(|_| !self.pending) else { return };
        let mut draft = self.draft.clone();
        draft.title = self.name.read(cx).value().to_owned();
        draft.notes = self.note.read(cx).value().to_owned();
        set_main_value(&mut draft, self.value.read(cx).value().to_owned());
        let moved = place.move_to(&vault, draft, cx);
        self.moving = Some(cx.spawn(async move |this, cx| {
            if let Err(trouble) = moved.await {
                let _ = this.update(cx, |this, cx| {
                    this.problem = Some(trouble);
                    cx.notify();
                });
            }
        }));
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
            self.vault.clone(),
            self.editing.clone(),
        );
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = match &editing {
                Some(id) => api.change_secret(&vault, id, &secret).await,
                None => api.create_secret(&vault, &secret).await,
            };
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match result {
                    Ok(_) => {
                        if let Some(place) = &this.place {
                            place.saved(cx);
                        }
                        crate::data::refresh::<crate::data::SecretsStatus>(cx);
                        cx.emit(DismissEvent);
                    }
                    Err(error) => this.problem = Some(secret_text(&error)),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl EventEmitter<DismissEvent> for Editor {}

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
        let place = self.place.as_ref().map(|place| {
            let (a, b) = (cx.entity().downgrade(), cx.entity().downgrade());
            place.field(
                &theme,
                move |open, _, cx| {
                    let _ = a.update(cx, |this, cx| {
                        if let Some(place) = &mut this.place {
                            place.open = open;
                        }
                        cx.notify();
                    });
                },
                move |vault, _, cx| {
                    let _ = b.update(cx, |this, cx| this.move_to(vault, cx));
                },
            )
        });
        let title = if self.editing.is_some() { "Edit secret" } else { "New secret" };
        let about = match (self.vault.as_str(), &self.title, crate::place::desktop()) {
            (_, Some(title), _) => format!("Everyone {title} is shared with can open it."),
            ("server", _, false) => "Apps can ask for it by name, like DB_PASSWORD.".into(),
            ("server", _, true) => "Every admin on this computer can open it.".into(),
            (_, _, false) => "Only you can open it, on any of your servers.".into(),
            (_, _, true) => "Only you can open it.".into(),
        };
        form(title, about, &theme)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .when(!self.loaded, |el| el.opacity(0.5))
                    .children(place)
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
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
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

#[derive(Clone, Copy, PartialEq)]
pub enum Showing {
    Plain,
    /// Shows what the keyring opens, so it closes when the keyring locks.
    Sealed,
    NewVault,
}

struct Form {
    view: AnyView,
    showing: Showing,
    /// Whether it was opened from a narrow window's list, to go back to.
    from_list: bool,
    _dismissed: Subscription,
}

pub struct Secrets {
    form: Option<Form>,
    opening: Option<Task<()>>,
    status: Entity<crate::data::Query<crate::data::SecretsStatus>>,
    open: String,
    lists: HashMap<String, Result<Vec<SecretSummary>, ApiError>>,
    shown: HashMap<String, Shown>,
    search: Entity<TextInput>,
    pending: bool,
    problem: Option<SharedString>,
    signed_in: bool,
    locked: Entity<LockedPane>,
    _watch: Task<()>,
}

impl Secrets {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let status = crate::data::query::<crate::data::SecretsStatus>(cx);
        crate::data::refresh::<crate::data::SecretsStatus>(cx);
        crate::sync::on(&["cloud"], cx, |this, cx| this.check_signed_in(cx));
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
                .height(36.)
        });
        let this = cx.entity().downgrade();
        search.update(cx, |field, _| {
            let cancel = this.clone();
            field.on_change(move |_, cx| {
                let _ = this.update(cx, |_, cx| cx.notify());
            });
            field.on_cancel(move |window, cx| {
                let _ = cancel.update(cx, |this, cx| {
                    this.search.update(cx, |field, cx| field.set_value("", cx));
                    window.blur(cx);
                    cx.notify();
                });
            });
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
        let this = cx.entity().downgrade();
        let locked = cx.new(|cx| LockedPane::new(this, search.clone(), cx));
        cx.observe(&locked, |this, locked, cx| {
            if this.form.as_ref().is_some_and(|f| f.showing == Showing::Sealed) && !locked.read(cx).is_unlocked(cx) {
                this.close(cx);
            }
            cx.notify();
        })
        .detach();
        Self {
            form: None,
            opening: None,
            status,
            locked,
            open: "personal".into(),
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
            let which = vault.which.clone();
            let api = api.clone();
            cx.spawn(async move |this, cx| {
                let list = api.secrets(&which).await;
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
        let (api, vault) = (cx.global::<Session>().api.clone(), self.open.clone());
        cx.spawn(async move |this, cx| {
            let found = api.secret(&vault, &id).await;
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
        let (api, vault) = (cx.global::<Session>().api.clone(), self.open.clone());
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = api.delete_secret(&vault, &id).await;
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
        let (api, vault) = (cx.global::<Session>().api.clone(), self.open.clone());
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = api.unlock_vault(&vault).await;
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

    fn title_of(&self, vault: &str, cx: &App) -> Option<String> {
        self.vaults(cx).into_iter().find(|v| v.which == vault).and_then(|v| v.title)
    }

    fn edit(&mut self, id: String,cx: &mut Context<Self>) {
        let vault = self.open.clone();
        let title = self.title_of(&vault, cx);
        let view = cx.new(|cx| Editor::new(vault, title, Some(id), cx));
        self.show("Edit secret", Showing::Plain, view, cx);
    }

    /// Puts a form where the vault's contents are, until it's dismissed or another vault is picked.
    pub fn show<V: Render + EventEmitter<DismissEvent>>(
        &mut self,
        title: &'static str,
        showing: Showing,
        view: Entity<V>,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.entity_id();
        let from_list = sidebar::listing(owner, cx) || self.form.as_ref().is_some_and(|f| f.from_list);
        let id = view.entity_id();
        let dismissed = cx.subscribe(&view, move |this, _, _: &DismissEvent, cx| {
            if this.form.as_ref().is_some_and(|f| f.view.entity_id() == id) {
                this.close(cx);
            }
        });
        self.form = Some(Form { view: view.into(), showing, from_list, _dismissed: dismissed });
        sidebar::show(owner, title, cx);
        sidebar::to_top(owner, cx);
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.form.take() else { return };
        let owner = cx.entity_id();
        if form.from_list {
            sidebar::back(owner, cx);
        } else if !sidebar::listing(owner, cx) {
            sidebar::show(owner, self.name_of(&self.open, cx), cx);
            sidebar::to_top(owner, cx);
        }
        cx.notify();
    }

    fn name_of(&self, which: &str, cx: &App) -> SharedString {
        if which == "personal" {
            return "Personal".into();
        }
        if let Some((_, name, ..)) = vault_kinds().into_iter().find(|(w, ..)| *w == which) {
            return name.into();
        }
        let sealed = self.locked.read(cx).vaults().into_iter().find(|v| v.name == which).map(|v| v.title);
        sealed.or_else(|| self.title_of(which, cx)).unwrap_or_default().into()
    }

    /// The vaults a new secret can go in, in the sidebar's order.
    fn place(&self, vault: &str, cx: &mut Context<Self>) -> Place {
        let pane = self.locked.read(cx);
        let unlocked = pane.is_unlocked(cx);
        let sealed = if unlocked { pane.vaults() } else { Vec::new() };
        let vaults = self.vaults(cx);
        let usable = |v: &&api::VaultView| !v.exists || v.unlocked;
        let mut options: Vec<(SharedString, SharedString)> = Vec::new();
        options.extend(sealed.iter().filter(|v| v.personal).map(|v| (v.name.clone().into(), "Personal".into())));
        for (which, name, ..) in vault_kinds() {
            if vaults.iter().filter(usable).any(|v| v.which == which) {
                options.push((which.into(), name.into()));
            }
        }
        options.extend(sealed.iter().filter(|v| !v.personal).map(|v| (v.name.clone().into(), v.title.clone().into())));
        options.extend(
            vaults.iter().filter(usable).filter_map(|v| Some((v.which.clone().into(), v.title.clone()?.into()))),
        );
        Place {
            secrets: cx.entity().downgrade(),
            vault: vault.to_owned(),
            options,
            keyring_locked: !unlocked,
            open: false,
        }
    }

    fn compose(&mut self, vault: String, draft: Option<Entry>, cx: &mut Context<Self>) -> Task<Result<(), SharedString>> {
        let place = self.place(&vault, cx);
        if let Some(sealed) = self.locked.read(cx).vaults().into_iter().find(|v| v.name == vault) {
            let made = self.locked.update(cx, |pane, cx| pane.compose(sealed, place, draft, cx));
            return cx.spawn(async move |this, cx| {
                let view = made.await?;
                let _ = this.update(cx, |this, cx| this.show("New secret", Showing::Sealed, view, cx));
                Ok(())
            });
        }
        let title = self.title_of(&vault, cx);
        let view = cx.new(|cx| Editor::new(vault, title, None, cx).placed(place, draft, cx));
        self.show("New secret", Showing::Plain, view, cx);
        Task::ready(Ok(()))
    }

    fn new_secret(&mut self, cx: &mut Context<Self>) {
        let shown = self.compose(self.open.clone(), None, cx);
        self.opening = Some(cx.spawn(async move |this, cx| {
            if let Err(trouble) = shown.await {
                let _ = this.update(cx, |this, cx| {
                    this.locked.update(cx, |pane, cx| pane.failed(trouble, cx));
                });
            }
        }));
    }

    /// Whether the vault that's showing is open, rather than asking to be set up or unlocked.
    fn usable(&self, cx: &App) -> bool {
        let pane = self.locked.read(cx);
        if self.open == "personal" || pane.vaults().iter().any(|v| v.name == self.open) {
            return pane.is_unlocked(cx);
        }
        self.vaults(cx).iter().any(|v| v.which == self.open && (!v.exists || v.unlocked))
    }

    fn bar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let owner = cx.entity_id();
        if self.form.is_some() || sidebar::listing(owner, cx) || !self.usable(cx) {
            return div().into_any_element();
        }
        let theme = *cx.global::<Theme>();
        let narrow = sidebar::stacked(owner, cx);
        let width = sidebar::window_width(owner, cx);
        let filtering = !self.search.read(cx).value().trim().is_empty();
        let field = sidebar::search_field(owner, &self.search, filtering, 44., 0., cx);
        let wide = if narrow { field.width } else { (width - 470.).clamp(120., 420.) };
        let search = div()
            .relative()
            .flex_none()
            .w(px(wide))
            .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                if this.search.focus_handle(cx).is_focused(window) {
                    window.blur(cx);
                }
            }))
            .child(sidebar::search_box(owner, &self.search, &field, window, cx));
        let new = button("new-secret", "", Variant::Primary, Size::Default, &theme)
            .when(narrow, |el| el.w(px(36.)).px_0())
            .child(icon("plus").size(px(12.)).text_color(Color::WHITE))
            .when(!narrow, |el| el.child("New"))
            .on_click(cx.listener(|this, _, _, cx| this.new_secret(cx)));
        let row = div().relative().flex().w_full().items_center();
        if narrow {
            row.justify_end().gap_2().child(search).child(new).into_any_element()
        } else {
            row.justify_center().pl(px(30.)).child(search).child(div().absolute().right_0().child(new)).into_any_element()
        }
    }

    fn change(&mut self, change: serde_json::Value, cx: &mut Context<Self>) {
        let (api, vault) = (cx.global::<Session>().api.clone(), self.open.clone());
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = api.change_vault(&vault, change).await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                if let Err(error) = result {
                    this.problem = Some(secret_text(&error));
                }
                crate::data::refresh::<crate::data::SecretsStatus>(cx);
                this.locked.update(cx, |pane, cx| pane.reopen(cx));
                cx.notify();
            });
        })
        .detach();
    }

    fn remove_vault(&mut self, cx: &mut Context<Self>) {
        let (api, vault) = (cx.global::<Session>().api.clone(), self.open.clone());
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = api.delete_vault(&vault).await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match result {
                    Ok(()) => this.select("personal".into(), cx),
                    Err(error) => this.problem = Some(secret_text(&error)),
                }
                crate::data::refresh::<crate::data::SecretsStatus>(cx);
                this.locked.update(cx, |pane, cx| pane.load(cx));
                cx.notify();
            });
        })
        .detach();
    }

    fn select(&mut self, which: String, cx: &mut Context<Self>) {
        self.open = which.clone();
        self.form = None;
        self.opening = None;
        self.problem = None;
        self.shown.clear();
        self.locked.update(cx, |pane, cx| pane.select(&which, cx));
        cx.notify();
    }

    fn named_header(
        &self,
        title: String,
        members: Vec<String>,
        about: Option<String>,
        extra: Vec<AnyElement>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sharing = if members.len() > 1 {
            format!("Shared with {} people.", members.len())
        } else {
            "Only you can open it.".to_owned()
        };
        let sharing = match about {
            Some(about) => format!("{sharing} {about}"),
            None => sharing,
        };
        let entity = cx.entity().downgrade();
        let people = button("vault-people", "", Variant::Outline, Size::Small, theme)
            .child(icon("users").size(px(12.)).text_color(theme.mist))
            .child("People")
            .on_click(move |_, _, cx| {
                let (entity, members) = (entity.clone(), members.clone());
                let _ = entity.clone().update(cx, |this, cx| {
                    let view = cx.new(|cx| PeoplePage::new(entity, members, cx));
                    this.show("People", Showing::Plain, view, cx);
                });
            });
        let delete = {
            let this = cx.entity().downgrade();
            dialog::confirm_button(
                "delete-vault",
                "Delete vault",
                format!("Delete {title}?"),
                "Its secrets are deleted for everyone it's shared with. This can't be undone.",
                self.pending,
                theme,
                move |cx| {
                    let _ = this.update(cx, |this, cx| this.remove_vault(cx));
                },
            )
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(20.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title),
                            )
                            .child(hint(sharing, theme)),
                    )
                    .children(extra)
                    .child(people)
                    .child(delete),
            )
            .into_any_element()
    }

    fn locked_header(&self, vault: Option<&LockedVault>, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let pane = self.locked.read(cx);
        let mut extra = Vec::new();
        if pane.is_unlocked(cx) {
            extra.push(
                button("lock-keyring", "", Variant::Outline, Size::Small, theme)
                    .child(icon("lock").size(px(12.)).text_color(theme.mist))
                    .child("Lock")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.locked.update(cx, |pane, cx| pane.lock(cx));
                    }))
                    .into_any_element(),
            );
            if let Some(view) = pane.keyring_view() {
                let weak = self.locked.downgrade();
                extra.push(
                    button("keyring-settings", "", Variant::Outline, Size::Small, theme)
                        .child(icon("key").size(px(12.)).text_color(theme.mist))
                        .child("Keyring")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let (weak, view) = (weak.clone(), view.clone());
                            let page = cx.new(|cx| KeyringPage::new(weak, view, cx));
                            this.show("Keyring", Showing::Sealed, page, cx);
                        }))
                        .into_any_element(),
                );
            }
        }
        match vault {
            Some(vault) if !vault.personal => self.named_header(
                vault.title.clone(),
                vault.members.clone(),
                Some(pick("Locked, so the server can't read it.", "Only the people in it can open it.").into()),
                extra,
                theme,
                cx,
            ),
            _ => div()
                .flex()
                .items_start()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD).child("Personal"))
                        .child(hint(pick("Only you can open it, and the server can't read it.", "Only you can open it."), theme)),
                )
                .children(extra)
                .into_any_element(),
        }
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
        let title = pick("These secrets are locked on this server", "These secrets are locked on this computer");
        let say = |text: &'static str| hint(text, theme).text_center();
        let mut card = gate("lock", title, theme)
            .child(say(pick(
                "This server can't open its copy of the key, usually after a firmware, TPM or Secure Boot change. Another server in this cluster that still has them shares them automatically.",
                "This computer can't open its copy of the key, usually after a firmware, TPM or Secure Boot change.",
            )));
        if crate::place::desktop() && !cloud {
            card = card.child(say("To unlock them with innaticalID, sign in to innaticalID in Settings first."));
        }
        if cloud {
            card = card.child(say(pick(
                "You can also unlock them with innaticalID. innaticalCloud only passes the key along, encrypted, and can't read it.",
                "You can also unlock them with innaticalID. innaticalID only passes the key along, encrypted, and can't read it.",
            )));
            card = match recovering {
                Some(url) => card.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .justify_center()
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
                        "Unlock with innaticalID",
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
                            cx.listener(move |this, _, _, cx| this.edit(edit.clone(), cx)),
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
        let locked_vaults = self.locked.read(cx).vaults();
        let locked = locked_vaults.iter().find(|v| v.name == self.open).cloned();
        if self.open == "personal" || locked.is_some() {
            let header = self.locked_header(locked.as_ref(), theme, cx);
            let named = locked.is_some_and(|v| !v.personal);
            return self
                .locked
                .update(cx, |pane, cx| pane.body(header, named, theme, cx));
        }
        let Some(view) = status.vaults.iter().find(|v| v.which == self.open).cloned() else {
            return div().into_any_element();
        };
        let header = match vault_kinds().into_iter().find(|(w, ..)| *w == self.open) {
            Some((_, name, _, about)) => div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(px(20.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(name),
                )
                .child(hint(about, theme))
                .into_any_element(),
            None => self.named_header(
                view.title.clone().unwrap_or_default(),
                view.members.clone().unwrap_or_default().into_iter().collect(),
                Some(format!("Deploys can use it as {}/NAME.", view.which)),
                Vec::new(),
                theme,
                cx,
            ),
        };
        let locked = view.exists && !view.unlocked;
        let named = view.title.is_some();
        let mut section = div().flex().flex_col().gap_5().when(named || !locked, |el| el.child(header));
        if locked {
            section = section.flex_grow(1.).child(centered(self.locked(view.recovering.clone(), theme, cx)));
        } else {
            let needle = self.search.read(cx).value().trim().to_lowercase();
            section = section.children(self.problem.clone().map(|p| problem(p, theme)));
            match self.lists.get(&self.open) {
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
        let making = self.form.as_ref().is_some_and(|f| f.showing == Showing::NewVault);
        let mut nav = Vec::new();
        let mut entries: Vec<(String, SharedString, &'static str, Option<bool>)> = Vec::new();
        entries.push(("personal".into(), "Personal".into(), "user", None));
        for (which, name, glyph, _) in vault_kinds() {
            if vaults.iter().any(|v| v.which == which) {
                entries.push((which.into(), name.into(), glyph, None));
            }
        }
        for vault in self.locked.read(cx).vaults() {
            if !vault.personal {
                let shared = vault.members.len() > 1;
                entries.push((vault.name.clone(), vault.title.clone().into(), "vault", Some(shared)));
            }
        }
        for vault in &vaults {
            if let Some(title) = &vault.title {
                let shared = vault.members.as_ref().is_some_and(|m| m.len() > 1);
                entries.push((vault.which.clone(), title.clone().into(), "server", Some(shared)));
            }
        }
        for (which, name, glyph, shared) in entries {
            let current = self.open == which && !making;
            let label = name.clone();
            let mut item = nav_item(cx.entity_id(), name, glyph, current, &theme, cx);
            if let Some(shared) = shared {
                item = item.relative().child(
                    div()
                        .absolute()
                        .right(px(14.))
                        .top_0()
                        .bottom_0()
                        .flex()
                        .items_center()
                        .child(
                            icon(if shared { "users" } else { "lock" })
                                .size(px(11.))
                                .text_color(theme.mist),
                        ),
                );
            }
            nav.push(
                item.on_click(cx.listener(move |this, _, _, cx| {
                    sidebar::show(cx.entity_id(), label.clone(), cx);
                    this.select(which.clone(), cx);
                }))
                .into_any_element(),
            );
        }
        let admin = vaults.iter().any(|v| v.which == "server") && !crate::place::desktop();
        let listing = sidebar::listing(cx.entity_id(), cx);
        nav.push(
            sidebar::sidebar_item("New vault", "plus", making && !listing, &theme)
                .id("new-vault")
                .on_click(cx.listener(move |this, _, _, cx| {
                    let entity = cx.entity().downgrade();
                    let view = cx.new(|cx| NewVault::new(entity, admin, cx));
                    this.show("New vault", Showing::NewVault, view, cx);
                }))
                .into_any_element(),
        );
        let body = match &self.form {
            Some(form) => centered(form.view.clone().into_any_element()).into_any_element(),
            None => self.vault(&theme, cx),
        };
        div()
            .flex()
            .flex_col()
            .flex_grow(1.)
            .child(split(cx.entity_id(), "secrets", nav, body, &theme, cx))
    }
}

struct NewVault {
    secrets: gpui::WeakEntity<Secrets>,
    admin: bool,
    deploys: bool,
    title: Entity<TextInput>,
    pending: bool,
    problem: Option<SharedString>,
}

impl NewVault {
    fn new(secrets: gpui::WeakEntity<Secrets>, admin: bool, cx: &mut Context<Self>) -> Self {
        let title = cx.new(|cx| TextInput::new(cx).placeholder("Family"));
        let this = cx.entity().downgrade();
        title.update(cx, |field, _| {
            field.on_change(move |_, cx| {
                let _ = this.update(cx, |_, cx| cx.notify());
            })
        });
        Self {
            secrets,
            admin,
            deploys: false,
            title,
            pending: false,
            problem: None,
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let title = self.title.read(cx).value().trim().to_owned();
        if title.is_empty() || self.pending {
            return;
        }
        let (api, secrets, deploys) = (
            cx.global::<Session>().api.clone(),
            self.secrets.clone(),
            self.deploys,
        );
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = api.create_vault(&title, deploys).await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match result {
                    Ok(made) => {
                        let _ = secrets.update(cx, |secrets, cx| {
                            secrets.locked.update(cx, |pane, cx| pane.load(cx));
                            sidebar::show(cx.entity_id(), title, cx);
                            secrets.select(made.name, cx);
                        });
                        crate::data::refresh::<crate::data::SecretsStatus>(cx);
                    }
                    Err(error) => this.problem = Some(secret_text(&error)),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl EventEmitter<DismissEvent> for NewVault {}

impl Render for NewVault {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let ready = !self.title.read(cx).value().trim().is_empty() && !self.pending;
        form("New vault", "Only you can open it at first. Share it with people afterwards.", &theme)
            .child(self.title.clone())
            .when(self.admin, |el| {
                let choice = |id: &'static str, deploys: bool, title: &'static str, about: &'static str, cx: &mut Context<Self>| {
                    let on = self.deploys == deploys;
                    div()
                        .id(id)
                        .flex()
                        .items_start()
                        .gap_3()
                        .p_3()
                        .rounded_xl()
                        .border_1()
                        .border_color(if on { theme.primary } else { theme.foreground.alpha(0.1) })
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.deploys = deploys;
                            cx.notify();
                        }))
                        .child(icon(if deploys { "server" } else { "lock" }).size(px(14.)).mt(px(3.)).text_color(theme.mist))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(div().text_size(px(14.)).font_weight(FontWeight::MEDIUM).child(title))
                                .child(hint(about, &theme)),
                        )
                };
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(choice("kind-locked", false, "Locked", "Encrypted on your devices. The server can't read it, so deploys can't use it.", cx))
                        .child(choice("kind-deploys", true, "For deploys", "The server can open it on its own, so apps can start before anyone signs in.", cx)),
                )
            })
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .child(dialog::footer([
                button("cancel", "Cancel", Variant::Ghost, Size::Default, &theme)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
                    .into_any_element(),
                button(
                    "create",
                    if self.pending { "Creating…" } else { "Create" },
                    Variant::Primary,
                    Size::Default,
                    &theme,
                )
                .disabled(!ready)
                .when(ready, |el| el.on_click(cx.listener(|this, _, _, cx| this.save(cx))))
                .into_any_element(),
            ]))
    }
}

struct PeoplePage {
    secrets: gpui::WeakEntity<Secrets>,
    people: Option<Result<Vec<VaultPerson>, SharedString>>,
    chosen: std::collections::BTreeSet<String>,
}

impl PeoplePage {
    fn new(secrets: gpui::WeakEntity<Secrets>, members: Vec<String>, cx: &mut Context<Self>) -> Self {
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let found = api.vault_people().await;
            let _ = this.update(cx, |this, cx| {
                this.people = Some(found.map_err(|e| secret_text(&e)));
                cx.notify();
            });
        })
        .detach();
        Self {
            secrets,
            people: None,
            chosen: members.into_iter().collect(),
        }
    }
}

impl EventEmitter<DismissEvent> for PeoplePage {}

impl Render for PeoplePage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let mut list = div().flex().flex_col().gap_1();
        match &self.people {
            None => list = list.child(hint("Loading…", &theme)),
            Some(Err(trouble)) => list = list.child(problem(trouble.clone(), &theme)),
            Some(Ok(people)) => {
                for person in people {
                    let on = self.chosen.contains(&person.id);
                    let id = person.id.clone();
                    let name = if person.me {
                        format!("{} (you)", person.name)
                    } else {
                        person.name.clone()
                    };
                    list = list.child(
                        div()
                            .id(SharedString::from(format!("person-{}", person.id)))
                            .flex()
                            .items_center()
                            .gap_3()
                            .px_2()
                            .py(px(6.))
                            .rounded_lg()
                            .cursor_pointer()
                            .hover(|el| el.bg(theme.hover))
                            .child(checkbox(
                                SharedString::from(format!("check-{}", person.id)),
                                on,
                                theme.primary,
                                &theme,
                            ))
                            .child(div().text_size(px(14.)).child(name))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !this.chosen.remove(&id) {
                                    this.chosen.insert(id.clone());
                                }
                                cx.notify();
                            })),
                    );
                }
            }
        }
        let ready = !self.chosen.is_empty() && matches!(self.people, Some(Ok(_)));
        form("Who can open it", "People you remove lose access right away, and the vault gets a new key.", &theme)
            .child(list)
            .child(dialog::footer([
                button("cancel", "Cancel", Variant::Ghost, Size::Default, &theme)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
                    .into_any_element(),
                button("save", "Save", Variant::Primary, Size::Default, &theme)
                    .disabled(!ready)
                    .when(ready, |el| {
                        el.on_click(cx.listener(|this, _, _, cx| {
                            let members: Vec<String> = this.chosen.iter().cloned().collect();
                            let _ = this.secrets.update(cx, |secrets, cx| {
                                secrets.change(serde_json::json!({ "members": members }), cx)
                            });
                            cx.emit(DismissEvent);
                        }))
                    })
                    .into_any_element(),
            ]))
    }
}
