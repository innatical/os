use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use api::{
    passwords::{CloudUnlock, Entry, Field, FieldKind, Kind, KeyringView, LockedVault, Opened, Unlocked},
    seal::{Keys, generate, totp::Totp},
};
use gpui::{
    AnyElement, AppContext, ClipboardItem, Context, DismissEvent, Entity, EventEmitter, FontWeight,
    InteractiveElement, IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Task,
    WeakEntity, Window, div, prelude::FluentBuilder, px,
};
use web_time::{Instant, SystemTime, UNIX_EPOCH};

use super::secrets::{Place, Secrets, Showing};
use crate::{
    MONO,
    color::Color,
    dialog,
    errors::error_text,
    format::day,
    parts::problem,
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, icon, icon_button},
};

const IDLE_LOCK: Duration = Duration::from_secs(15 * 60);
const DESKTOP_IDLE_LOCK: Duration = Duration::from_secs(5 * 60);
const CLIPBOARD_CLEAR: Duration = Duration::from_secs(60);
const MIN_PASSWORD: usize = 10;

#[derive(Default)]
pub struct KeyringState {
    unlocked: Option<Unlocked>,
}

impl gpui::Global for KeyringState {}

#[derive(Default)]
struct KeyringUse(Option<Instant>);

impl gpui::Global for KeyringUse {}

fn unlocked(cx: &gpui::App) -> Option<Unlocked> {
    cx.try_global::<KeyringState>().and_then(|s| s.unlocked.clone())
}

fn touch(cx: &mut gpui::App) {
    cx.default_global::<KeyringUse>().0 = Some(Instant::now());
}

pub fn lock_keyring(cx: &mut gpui::App) {
    if unlocked(cx).is_some() {
        cx.default_global::<KeyringState>().unlocked = None;
    }
    cx.default_global::<KeyringUse>().0 = None;
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn hint(text: impl Into<SharedString>, theme: &Theme) -> gpui::Div {
    div().text_size(px(14.)).text_color(theme.mist).child(text.into())
}

fn label(text: impl Into<SharedString>, theme: &Theme) -> gpui::Div {
    div()
        .text_size(px(14.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.mist)
        .child(text.into())
}

fn text(error: &api::ApiError) -> SharedString {
    match error.code.as_str() {
        "no_cloud_unlock" => "innaticalID unlock isn't turned on for this keyring.".into(),
        "account_key_changed" => crate::place::pick(
            "Your innaticalID encryption key changed, so this server won't trust it until an admin checks it.",
            "Your innaticalID encryption key changed, so this computer won't trust it until an admin checks it.",
        )
        .into(),
        "items_changed" => "Someone changed this vault at the same time. Try again.".into(),
        _ => error_text(error).into(),
    }
}

fn copy_secret(value: String, cx: &mut gpui::App) {
    cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
    cx.spawn(async move |cx| {
        cx.background_executor().timer(CLIPBOARD_CLEAR).await;
        cx.update(|cx| {
            let same = cx
                .read_from_clipboard()
                .and_then(|item| item.text())
                .is_some_and(|text| text == value);
            if same {
                cx.write_to_clipboard(ClipboardItem::new_string(String::new()));
            }
        });
    })
    .detach();
}

fn password_problem(password: &str, confirm: &str) -> Option<&'static str> {
    if password.chars().count() < MIN_PASSWORD {
        Some("Use at least 10 characters.")
    } else if password != confirm {
        Some("The passwords don't match.")
    } else {
        None
    }
}

pub struct LockedPane {
    secrets: WeakEntity<Secrets>,
    keyring: Option<Result<KeyringView, SharedString>>,
    vaults: Option<Result<Vec<LockedVault>, SharedString>>,
    opened: HashMap<String, Result<Opened, SharedString>>,
    open: String,
    search: Entity<TextInput>,
    password: Entity<TextInput>,
    confirm: Entity<TextInput>,
    expanded: Option<String>,
    revealed: HashSet<String>,
    waiting: Option<(Arc<Keys>, CloudUnlock)>,
    pending: bool,
    problem: Option<SharedString>,
    _tick: Task<()>,
}

impl LockedPane {
    pub fn new(secrets: WeakEntity<Secrets>, search: Entity<TextInput>, cx: &mut Context<Self>) -> Self {
        let password = cx.new(|cx| TextInput::new(cx).placeholder("Password").secret());
        let confirm = cx.new(|cx| TextInput::new(cx).placeholder("Type it again").secret());
        for field in [&password, &confirm] {
            let this = cx.entity().downgrade();
            field.update(cx, |field, _| {
                field.on_change(move |_, cx| {
                    let _ = this.update(cx, |_, cx| cx.notify());
                })
            });
        }
        let this = cx.entity().downgrade();
        password.update(cx, |field, _| {
            field.on_submit(move |_, cx| {
                let _ = this.update(cx, |this, cx| this.submit_password(cx));
            })
        });
        let this = cx.entity().downgrade();
        confirm.update(cx, |field, _| {
            field.on_submit(move |_, cx| {
                let _ = this.update(cx, |this, cx| this.submit_password(cx));
            })
        });
        cx.on_release(|_, cx| lock_keyring(cx)).detach();
        crate::sync::on(&["locked", "keyring"], cx, |this, cx| this.refresh(cx));
        cx.observe_global::<KeyringState>(|this, cx| {
            this.opened.clear();
            this.waiting = None;
            this.load(cx);
        })
        .detach();
        let tick = cx.spawn(async move |this, cx| {
            let mut seconds = 0u64;
            loop {
                crate::poll::wait(Duration::from_secs(1), cx).await;
                seconds += 1;
                let Ok(()) = this.update(cx, |this, cx| this.tick(seconds, cx)) else {
                    break;
                };
            }
        });
        let mut pane = Self {
            secrets,
            keyring: None,
            vaults: None,
            opened: HashMap::new(),
            open: "personal".into(),
            search,
            password,
            confirm,
            expanded: None,
            revealed: HashSet::new(),
            waiting: None,
            pending: false,
            problem: None,
            _tick: tick,
        };
        pane.load(cx);
        pane
    }

    pub fn vaults(&self) -> Vec<LockedVault> {
        match &self.vaults {
            Some(Ok(vaults)) => vaults.clone(),
            _ => Vec::new(),
        }
    }

    pub fn select(&mut self, name: &str, cx: &mut Context<Self>) {
        if self.open != name {
            self.open = name.to_owned();
            self.expanded = None;
            self.revealed.clear();
            self.problem = None;
            self.open_current(cx);
            cx.notify();
        }
    }

    fn tick(&mut self, seconds: u64, cx: &mut Context<Self>) {
        let limit = if crate::place::desktop() { DESKTOP_IDLE_LOCK } else { IDLE_LOCK };
        let idle = cx
            .try_global::<KeyringUse>()
            .and_then(|s| s.0)
            .is_some_and(|used| used.elapsed() > limit);
        if idle && unlocked(cx).is_some() {
            self.lock(cx);
            return;
        }
        if self.waiting.is_some() && seconds.is_multiple_of(2) {
            self.poll_cloud(cx);
        }
        if self.expanded.is_some() {
            cx.notify();
        }
    }

    pub fn load(&mut self, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let keyring = api.keyring().await;
            let vaults = api.locked_vaults().await;
            let _ = this.update(cx, |this, cx| {
                this.keyring = Some(keyring.map_err(|e| text(&e)));
                this.vaults = Some(vaults.map_err(|e| text(&e)));
                this.opened.clear();
                this.open_current(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        let keys = unlocked(cx);
        cx.spawn(async move |this, cx| {
            let (keyring, vaults) = futures::join!(api.keyring(), api.locked_vaults());
            let Ok(opened) = this.update(cx, |this, cx| {
                if let Ok(keyring) = keyring {
                    this.keyring = Some(Ok(keyring));
                }
                if let Ok(vaults) = &vaults {
                    this.vaults = Some(Ok(vaults.clone()));
                    this.opened.retain(|id, _| vaults.iter().any(|v| &v.id == id));
                }
                cx.notify();
                this.opened.keys().cloned().collect::<Vec<_>>()
            }) else {
                return;
            };
            let (Some(keys), Ok(vaults)) = (keys, vaults) else { return };
            for vault in vaults.into_iter().filter(|v| opened.contains(&v.id)) {
                let (api, keys, id) = (api.clone(), keys.clone(), vault.id.clone());
                let fresh = cx
                    .background_spawn(async move { api.open_locked(&keys, &vault).await })
                    .await;
                if let Ok(fresh) = fresh {
                    let _ = this.update(cx, |this, cx| {
                        this.opened.insert(id, Ok(fresh));
                        cx.notify();
                    });
                }
            }
            let _ = this.update(cx, |this, cx| this.open_current(cx));
        })
        .detach();
    }

    fn current(&self) -> Option<LockedVault> {
        self.vaults().into_iter().find(|v| v.name == self.open)
    }

    fn open_current(&mut self, cx: &mut Context<Self>) {
        let (Some(keys), Some(vault)) = (unlocked(cx), self.current()) else {
            return;
        };
        if self.opened.contains_key(&vault.id) {
            return;
        }
        let api = cx.global::<Session>().api.clone();
        let id = vault.id.clone();
        cx.spawn(async move |this, cx| {
            let opened = cx
                .background_spawn(async move { api.open_locked(&keys, &vault).await })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.opened.insert(id, opened.map_err(|e| text(&e)));
                cx.notify();
            });
        })
        .detach();
    }

    pub fn reopen(&mut self, cx: &mut Context<Self>) {
        if let Some(vault) = self.current() {
            self.opened.remove(&vault.id);
        }
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let vaults = api.locked_vaults().await;
            let _ = this.update(cx, |this, cx| {
                if let Ok(vaults) = vaults {
                    this.vaults = Some(Ok(vaults));
                }
                this.open_current(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn unlocked_with(&mut self, keys: Unlocked, cx: &mut Context<Self>) {
        cx.default_global::<KeyringState>().unlocked = Some(keys.clone());
        touch(cx);
        if crate::place::desktop() {
            let api = cx.global::<Session>().api.clone();
            cx.background_spawn(async move {
                let _ = api.share_keyring_session(&keys).await;
            })
            .detach();
        }
        self.password.update(cx, |f, cx| f.clear(cx));
        self.confirm.update(cx, |f, cx| f.clear(cx));
        self.waiting = None;
        self.problem = None;
        self.opened.clear();
        self.load(cx);
    }

    pub fn lock(&mut self, cx: &mut Context<Self>) {
        cx.default_global::<KeyringState>().unlocked = None;
        cx.default_global::<KeyringUse>().0 = None;
        self.opened.clear();
        self.expanded = None;
        self.revealed.clear();
        cx.notify();
    }

    fn submit_password(&mut self, cx: &mut Context<Self>) {
        if crate::place::desktop() && !self.changed() {
            return self.desktop_unlock(cx);
        }
        match &self.keyring {
            Some(Ok(view)) if view.keyring.is_none() => self.set_up(true, cx),
            Some(Ok(_)) => self.unlock_password(cx),
            _ => {}
        }
    }

    fn changed(&self) -> bool {
        matches!(&self.keyring, Some(Ok(view)) if view.changed)
    }

    fn desktop_unlock(&mut self, cx: &mut Context<Self>) {
        let password = self.password.read(cx).value().to_owned();
        if password.is_empty() || self.pending {
            return;
        }
        let api = cx.global::<Session>().api.clone();
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { api.open_keyring(&password).await })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match result {
                    Ok(keys) => this.unlocked_with(keys, cx),
                    Err(error) if error.code == "keyring_password_changed" => {
                        this.password.update(cx, |f, cx| f.clear(cx));
                        this.load(cx);
                    }
                    Err(error) if error.code == "invalid_credentials" => {
                        this.problem = Some("That password isn't right.".into())
                    }
                    Err(error) => this.problem = Some(text(&error)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn desktop_gate(&self, view: &KeyringView, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let changed = view.changed;
        let cloud = view.keyring.as_ref().is_some_and(|k| k.cloud.is_some());
        let ready = !self.pending && !self.password.read(cx).value().is_empty();
        let mut card = if changed {
            let about = if cloud {
                "Your keyring still opens with your previous password. Enter it once, or unlock with innaticalID, and it opens with your new one from then on."
            } else {
                "Your keyring still opens with your previous password. Enter it once, and it opens with your new one from then on."
            };
            gate("lock", "Your sign-in password changed", theme).child(hint(about, theme).text_center())
        } else {
            gate("lock", "Your passwords are locked", theme)
                .child(hint("Enter your sign-in password to open them.", theme).text_center())
        };
        card = card.child(
            div()
                .w_full()
                .max_w(px(360.))
                .mt_2()
                .flex()
                .gap_2()
                .child(div().flex_1().min_w_0().child(self.password.clone()))
                .child(
                    button("unlock-desktop", if self.pending { "Unlocking…" } else { "Unlock" }, Variant::Primary, Size::Large, theme)
                        .disabled(!ready)
                        .when(ready, |el| el.on_click(cx.listener(|this, _, _, cx| this.submit_password(cx)))),
                ),
        );
        if changed && cloud {
            card = match &self.waiting {
                Some((_, started)) => {
                    let url = started.url.clone();
                    card.child(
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
                    )
                }
                None => card.child(
                    button("unlock-cloud", "Unlock with innaticalID", Variant::Outline, Size::Default, theme)
                        .disabled(self.pending)
                        .when(!self.pending, |el| el.on_click(cx.listener(|this, _, _, cx| this.unlock_cloud(cx)))),
                ),
            };
        }
        card.children(self.problem.clone().map(|p| problem(p, theme)))
            .into_any_element()
    }

    fn set_up(&mut self, with_password: bool, cx: &mut Context<Self>) {
        let Some(Ok(view)) = self.keyring.clone() else {
            return;
        };
        let password = self.password.read(cx).value().to_owned();
        let confirm = self.confirm.read(cx).value().to_owned();
        if self.pending {
            return;
        }
        if with_password && let Some(trouble) = password_problem(&password, &confirm) {
            self.problem = Some(trouble.into());
            cx.notify();
            return;
        }
        let api = cx.global::<Session>().api.clone();
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let password = with_password.then_some(password);
                    let keys = api.create_keyring(&view, password.as_deref()).await?;
                    if view.linked {
                        api.enable_cloud_unlock(&keys).await?;
                    }
                    Ok::<_, api::ApiError>(keys)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match result {
                    Ok(keys) => this.unlocked_with(keys, cx),
                    Err(error) => {
                        this.problem = Some(text(&error));
                        this.load(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn unlock_password(&mut self, cx: &mut Context<Self>) {
        let Some(Ok(view)) = self.keyring.clone() else {
            return;
        };
        let password = self.password.read(cx).value().to_owned();
        if password.is_empty() || self.pending {
            return;
        }
        let api = cx.global::<Session>().api.clone();
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    if crate::place::desktop() {
                        api.previous_keyring_password(&view, &password).await
                    } else {
                        Unlocked::with_password(&view, &password)
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match result {
                    Ok(keys) => this.unlocked_with(keys, cx),
                    Err(error) => this.problem = Some(text(&error)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn unlock_cloud(&mut self, cx: &mut Context<Self>) {
        if self.pending {
            return;
        }
        let api = cx.global::<Session>().api.clone();
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let started = cx
                .background_spawn(async move { api.start_cloud_unlock().await })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match started {
                    Ok((holder, started)) => {
                        cx.open_url(&started.url);
                        this.waiting = Some((holder, started));
                    }
                    Err(error) => this.problem = Some(text(&error)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn poll_cloud(&mut self, cx: &mut Context<Self>) {
        let (Some((holder, started)), Some(Ok(view))) = (self.waiting.clone(), self.keyring.clone())
        else {
            return;
        };
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let status = cx
                .background_spawn(async move { api.cloud_unlock_status(&view, &holder, &started).await })
                .await;
            let _ = this.update(cx, |this, cx| {
                match status {
                    Ok(Some(keys)) => this.unlocked_with(keys, cx),
                    Ok(None) => {}
                    Err(error) => {
                        this.waiting = None;
                        this.problem = Some(text(&error));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn edit(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(vault) = self.current() else {
            return;
        };
        let Some(Ok(opened)) = self.opened.get(&vault.id).cloned() else {
            return;
        };
        let Some(entry) = opened.entries.iter().find(|(i, _)| *i == id).map(|(_, entry)| entry.clone()) else {
            return;
        };
        touch(cx);
        let pane = cx.entity().downgrade();
        let view = cx.new(|cx| EntryEditor::new(pane, opened, Some((id, entry)), cx));
        let _ = self.secrets.update(cx, |secrets, cx| secrets.show("Edit secret", Showing::Sealed, view, cx));
    }

    /// Makes the form for a new entry in `vault`, opening the vault first if it hasn't been.
    pub fn compose(
        &mut self,
        vault: LockedVault,
        place: Place,
        draft: Option<Entry>,
        cx: &mut Context<Self>,
    ) -> Task<Result<Entity<EntryEditor>, SharedString>> {
        touch(cx);
        if let Some(Ok(opened)) = self.opened.get(&vault.id).cloned() {
            return Task::ready(Ok(Self::new_entry(opened, place, draft, cx)));
        }
        let Some(keys) = unlocked(cx) else {
            return Task::ready(Err("Unlock your keyring first.".into()));
        };
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let id = vault.id.clone();
            let opened = cx
                .background_spawn(async move { api.open_locked(&keys, &vault).await })
                .await
                .map_err(|e| text(&e))?;
            this.update(cx, |this, cx| {
                if unlocked(cx).is_none() {
                    return Err("Unlock your keyring first.".into());
                }
                this.opened.insert(id, Ok(opened.clone()));
                Ok(Self::new_entry(opened, place, draft, cx))
            })
            .unwrap_or_else(|_| Err("The window was closed.".into()))
        })
    }

    fn new_entry(opened: Opened, place: Place, draft: Option<Entry>, cx: &mut Context<Self>) -> Entity<EntryEditor> {
        let pane = cx.entity().downgrade();
        cx.new(|cx| {
            let mut editor = EntryEditor::new(pane, opened, None, cx);
            editor.place = Some(place);
            if let Some(draft) = draft {
                editor.load(draft, cx);
            }
            editor
        })
    }

    pub fn failed(&mut self, trouble: SharedString, cx: &mut Context<Self>) {
        self.problem = Some(trouble);
        cx.notify();
    }

    fn delete(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(vault) = self.current() else {
            return;
        };
        let Some(Ok(opened)) = self.opened.get(&vault.id).cloned() else {
            return;
        };
        let api = cx.global::<Session>().api.clone();
        self.pending = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = api.delete_entry(&opened, &id).await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                this.expanded = None;
                if let Err(error) = result {
                    this.problem = Some(text(&error));
                }
                this.reopen(cx);
            });
        })
        .detach();
    }

    fn setup_gate(&self, view: &KeyringView, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let password = self.password.read(cx).value().to_owned();
        let confirm = self.confirm.read(cx).value().to_owned();
        let ready = !self.pending && password_problem(&password, &confirm).is_none();
        let about = crate::place::pick(
            "Your keyring opens your locked vaults. They're encrypted on this device before they're saved, so the server only ever stores them sealed and can't read them.",
            "Your keyring opens your locked vaults. They're encrypted before they're saved, so nobody else who uses this computer can read them.",
        );
        let choice = if view.linked {
            "You'll unlock it with innaticalID. You can also add a password, which you'd need if innaticalID isn't reachable."
        } else {
            "Pick a password only you know. Nobody can reset it, so if you forget it, your locked vaults are gone."
        };
        let mut form = div()
            .w_full()
            .max_w(px(360.))
            .mt_2()
            .flex()
            .flex_col()
            .gap_2()
            .child(self.password.clone())
            .child(self.confirm.clone())
            .children(self.problem.clone().map(|p| problem(p, theme)))
            .child(
                button("setup", if self.pending { "Setting up…" } else { "Create keyring" }, Variant::Primary, Size::Large, theme)
                    .w_full()
                    .mt_2()
                    .disabled(!ready)
                    .when(ready, |el| el.on_click(cx.listener(|this, _, _, cx| this.set_up(true, cx)))),
            );
        if view.linked {
            form = form.child(
                button("setup-cloud", if self.pending { "Setting up…" } else { "Use innaticalID only" }, Variant::Outline, Size::Large, theme)
                    .w_full()
                    .disabled(self.pending)
                    .when(!self.pending, |el| el.on_click(cx.listener(|this, _, _, cx| this.set_up(false, cx)))),
            );
        }
        gate("key", "Set up your keyring", theme)
            .child(hint(about, theme).text_center())
            .child(hint(choice, theme).text_center())
            .child(form)
            .into_any_element()
    }

    fn unlock_gate(&self, view: &KeyringView, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let keyring = view.keyring.as_ref().expect("unlock needs a keyring");
        let mut card = gate("lock", "Your keyring is locked", theme)
            .child(hint("Unlock it to open your locked vaults on this device.", theme).text_center());
        if keyring.password.is_some() {
            let ready = !self.pending && !self.password.read(cx).value().is_empty();
            card = card.child(
                div()
                    .w_full()
                    .max_w(px(360.))
                    .mt_2()
                    .flex()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(self.password.clone()))
                    .child(
                        button("unlock-password", if self.pending && self.waiting.is_none() { "Unlocking…" } else { "Unlock" }, Variant::Primary, Size::Large, theme)
                            .disabled(!ready)
                            .when(ready, |el| el.on_click(cx.listener(|this, _, _, cx| this.unlock_password(cx)))),
                    ),
            );
        }
        if keyring.cloud.is_some() {
            card = match &self.waiting {
                Some((_, started)) => {
                    let url = started.url.clone();
                    card.child(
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
                    )
                }
                None => card.child(
                    button(
                        "unlock-cloud",
                        "Unlock with innaticalID",
                        if keyring.password.is_some() { Variant::Outline } else { Variant::Primary },
                        Size::Default,
                        theme,
                    )
                    .disabled(self.pending)
                    .when(!self.pending, |el| el.on_click(cx.listener(|this, _, _, cx| this.unlock_cloud(cx)))),
                ),
            };
        }
        card.children(self.problem.clone().map(|p| problem(p, theme)))
            .into_any_element()
    }

    fn field_row(&self, item: &str, field: &Field, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if field.value.is_empty() {
            return None;
        }
        let reveal_id = format!("{item}:{}", field.key);
        let revealed = self.revealed.contains(&reveal_id);
        let (shown, copy, extra): (SharedString, String, Option<SharedString>) = match field.kind {
            FieldKind::Totp => match Totp::parse(&field.value) {
                Some(totp) => {
                    let unix = now().max(0) as u64;
                    let code = totp.code(unix);
                    let pretty = if code.len() == 6 {
                        format!("{} {}", &code[..3], &code[3..])
                    } else {
                        code.clone()
                    };
                    (pretty.into(), code, Some(format!("{}s", totp.remaining(unix)).into()))
                }
                None => ("Not a valid setup key".into(), String::new(), None),
            },
            FieldKind::Hidden if !revealed => ("••••••••••••".into(), field.value.clone(), None),
            _ => (field.value.clone().into(), field.value.clone(), None),
        };
        let hidden = field.kind == FieldKind::Hidden;
        let mono = matches!(field.kind, FieldKind::Hidden | FieldKind::Totp) || field.key == "public";
        let mut row = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().text_size(px(12.)).text_color(theme.mist).child(field.label.clone()))
                    .child(
                        div()
                            .text_size(px(14.))
                            .when(mono, |el| el.font_family(MONO))
                            .when(field.kind != FieldKind::Multiline || !revealed, |el| el.truncate())
                            .child(shown),
                    ),
            )
            .children(extra.map(|left| div().text_size(px(12.)).text_color(theme.mist).child(left)));
        if hidden {
            let id = reveal_id.clone();
            row = row.child(
                icon_button(SharedString::from(format!("reveal-{reveal_id}")), if revealed { "eye-slash" } else { "eye" }, theme)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        touch(cx);
                        if !this.revealed.remove(&id) {
                            this.revealed.insert(id.clone());
                        }
                        cx.notify();
                    })),
            );
        }
        if !copy.is_empty() {
            let secret = matches!(field.kind, FieldKind::Hidden | FieldKind::Totp);
            row = row.child(
                icon_button(SharedString::from(format!("copy-{reveal_id}")), "copy", theme).on_click(move |_, _, cx| {
                    touch(cx);
                    if secret {
                        copy_secret(copy.clone(), cx);
                    } else {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                    }
                }),
            );
        }
        Some(row.into_any_element())
    }

    fn entry_row(&self, id: &str, entry: &Entry, first: bool, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let open = self.expanded.as_deref() == Some(id);
        let toggle = id.to_owned();
        let mut row = div()
            .flex()
            .flex_col()
            .when(!first, |el| el.border_t_1().border_color(theme.foreground.alpha(0.1)))
            .child(
                div()
                    .id(SharedString::from(format!("entry-{id}")))
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .py_3()
                    .cursor_pointer()
                    .hover(|el| el.bg(theme.hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        touch(cx);
                        this.revealed.clear();
                        this.expanded = if this.expanded.as_deref() == Some(toggle.as_str()) {
                            None
                        } else {
                            Some(toggle.clone())
                        };
                        cx.notify();
                    }))
                    .child(
                        div()
                            .size(px(32.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_lg()
                            .bg(theme.foreground.alpha(0.06))
                            .child(icon(entry.kind.icon()).size(px(14.)).text_color(theme.mist)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(div().truncate().font_weight(FontWeight::MEDIUM).child(entry.title.clone()))
                                    .when(entry.favorite, |el| el.child(icon("solid-star").size(px(11.)).text_color(theme.mist))),
                            )
                            .child(div().truncate().text_size(px(14.)).text_color(theme.mist).child(entry.subtitle())),
                    )
                    .child(icon(if open { "chevron-down" } else { "chevron-right" }).size(px(12.)).text_color(theme.mist)),
            );
        if open {
            let mut details = div().flex().flex_col().gap_3().px_4().pb_4().pl(px(60.));
            for field in &entry.fields {
                details = details.children(self.field_row(id, field, theme, cx));
            }
            for (n, url) in entry.urls.iter().enumerate() {
                let target = if url.contains("://") { url.clone() } else { format!("https://{url}") };
                details = details.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(div().text_size(px(12.)).text_color(theme.mist).child("Website"))
                                .child(div().truncate().text_size(px(14.)).child(url.clone())),
                        )
                        .child(
                            icon_button(SharedString::from(format!("visit-{id}-{n}")), "arrow-up-right-from-square", theme)
                                .on_click(move |_, _, cx| cx.open_url(&target)),
                        ),
                );
            }
            if !entry.notes.is_empty() {
                details = details.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().text_size(px(12.)).text_color(theme.mist).child("Notes"))
                        .child(div().text_size(px(14.)).child(entry.notes.clone())),
                );
            }
            if !entry.history.is_empty() {
                let mut history = div().flex().flex_col().gap_1().child(div().text_size(px(12.)).text_color(theme.mist).child("Earlier values"));
                for (n, past) in entry.history.iter().take(5).enumerate() {
                    let value = past.value.clone();
                    history = history.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_size(px(13.))
                            .text_color(theme.mist)
                            .child(div().flex_1().min_w_0().truncate().child(format!("{} until {}", past.label, day(past.until))))
                            .child(
                                icon_button(SharedString::from(format!("past-{id}-{n}")), "copy", theme)
                                    .on_click(move |_, _, cx| copy_secret(value.clone(), cx)),
                            ),
                    );
                }
                details = details.child(history);
            }
            let (edit, gone, title) = (id.to_owned(), id.to_owned(), entry.title.clone());
            details = details.child(
                div()
                    .flex()
                    .gap_2()
                    .pt_1()
                    .child(
                        button(SharedString::from(format!("edit-{id}")), "Edit", Variant::Outline, Size::Small, theme)
                            .on_click(cx.listener(move |this, _, _, cx| this.edit(edit.clone(), cx))),
                    )
                    .child({
                        let this = cx.entity().downgrade();
                        dialog::confirm_button(
                            format!("delete-{id}"),
                            "Delete",
                            format!("Delete {title}?"),
                            "It's deleted for everyone who can open this vault. This can't be undone.",
                            self.pending,
                            theme,
                            move |cx| {
                                let id = gone.clone();
                                let _ = this.update(cx, |this, cx| this.delete(id, cx));
                            },
                        )
                    }),
            );
            row = row.child(details);
        }
        row.into_any_element()
    }

    fn opened_list(&self, vault: &LockedVault, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut section = div().flex().flex_col().gap_5();
        section = section.children(self.problem.clone().map(|p| problem(p, theme)));
        match self.opened.get(&vault.id) {
            None => section = section.child(hint("Opening…", theme)),
            Some(Err(trouble)) => section = section.child(problem(trouble.clone(), theme)),
            Some(Ok(opened)) => {
                let query = self.search.read(cx).value().to_owned();
                let shown: Vec<&(String, Entry)> = opened.entries.iter().filter(|(_, e)| e.matches(&query)).collect();
                if shown.is_empty() {
                    section = section.child(hint(
                        if query.trim().is_empty() {
                            "Nothing here yet. Add logins, cards, notes, keys and anything else you'd rather not write down."
                        } else {
                            "Nothing matches."
                        },
                        theme,
                    ));
                } else {
                    let mut list = div().flex().flex_col().rounded_2xl().border_1().border_color(theme.foreground.alpha(0.1));
                    for (i, (id, entry)) in shown.into_iter().enumerate() {
                        list = list.child(self.entry_row(id, entry, i == 0, theme, cx));
                    }
                    section = section.child(list);
                }
            }
        }
        section.into_any_element()
    }

    /// `named` vaults keep their header while locked, for its buttons.
    pub fn body(&self, header: AnyElement, named: bool, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let gate = match &self.keyring {
            Some(Ok(view)) if crate::place::desktop() && unlocked(cx).is_none() => {
                Some(self.desktop_gate(view, theme, cx))
            }
            Some(Ok(view)) if view.keyring.is_none() => Some(self.setup_gate(view, theme, cx)),
            Some(Ok(view)) if unlocked(cx).is_none() => Some(self.unlock_gate(view, theme, cx)),
            _ => None,
        };
        let mut section = div().flex().flex_col().gap_5().when(named || gate.is_none(), |el| el.child(header));
        if let Some(gate) = gate {
            return section.flex_grow(1.).child(centered(gate)).into_any_element();
        }
        match &self.keyring {
            None => return section.child(hint("Loading…", theme)).into_any_element(),
            Some(Err(trouble)) => return section.child(problem(trouble.clone(), theme)).into_any_element(),
            Some(Ok(_)) => {}
        }
        match self.current() {
            Some(vault) => section = section.child(self.opened_list(&vault, theme, cx)),
            None => section = section.child(hint("Loading…", theme)),
        }
        section
            .child(div().text_size(px(12.)).text_color(theme.mist).child(if crate::place::desktop() {
                "Encrypted with your sign-in password and this computer's security chip. It asks for your password each time you open it, and locks when you close it, lock the screen or leave it for 5 minutes."
            } else {
                "Encrypted on this device. The server only stores it sealed. It locks itself after 15 minutes without use."
            }))
            .into_any_element()
    }

    pub fn is_unlocked(&self, cx: &gpui::App) -> bool {
        unlocked(cx).is_some()
    }

    pub fn keyring_view(&self) -> Option<KeyringView> {
        match &self.keyring {
            Some(Ok(view)) => Some(view.clone()),
            _ => None,
        }
    }
}

/// What a vault shows in place of its contents until it's open.
pub fn gate(glyph: &str, title: impl Into<SharedString>, theme: &Theme) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .gap_3()
        .w_full()
        .max_w(px(440.))
        .child(icon(glyph).size(px(32.)).mb_1().text_color(theme.mist))
        .child(div().text_center().text_size(px(22.)).font_weight(FontWeight::SEMIBOLD).child(title.into()))
}

/// Puts a [`gate`] or a [`form`] in the middle of the space it has.
pub fn centered(content: AnyElement) -> gpui::Div {
    div().flex().flex_col().flex_grow(1.).items_center().justify_center().child(content)
}

/// A form that takes the place of the vault's contents.
pub fn form(title: impl Into<SharedString>, about: impl Into<SharedString>, theme: &Theme) -> gpui::Div {
    div().flex().flex_col().gap_6().w_full().max_w(px(560.)).child(
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().text_size(px(22.)).font_weight(FontWeight::SEMIBOLD).child(title.into()))
            .child(hint(about, theme)),
    )
}

struct FieldInput {
    field: Field,
    input: Entity<TextInput>,
}

pub struct EntryEditor {
    pane: WeakEntity<LockedPane>,
    opened: Opened,
    id: Option<String>,
    old: Option<Entry>,
    place: Option<Place>,
    moving: Option<Task<()>>,
    kind: Kind,
    favorite: bool,
    title: Entity<TextInput>,
    fields: Vec<FieldInput>,
    urls: Entity<TextInput>,
    notes: Entity<TextInput>,
    custom_label: Entity<TextInput>,
    pending: bool,
    problem: Option<SharedString>,
}

impl EntryEditor {
    fn new(
        pane: WeakEntity<LockedPane>,
        opened: Opened,
        editing: Option<(String, Entry)>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (id, entry) = editing.unzip();
        let title = cx.new(|cx| TextInput::new(cx).placeholder("Title"));
        let urls = cx.new(|cx| TextInput::new(cx).placeholder("example.com, one per line").rows(2));
        let notes = cx.new(|cx| TextInput::new(cx).placeholder("Optional").rows(3));
        let custom_label = cx.new(|cx| TextInput::new(cx).placeholder("New field name"));
        for input in [&title, &urls, &notes, &custom_label] {
            Self::watch(input, cx);
        }
        let mut editor = Self {
            pane,
            opened,
            id,
            old: entry.clone(),
            place: None,
            moving: None,
            kind: Kind::Login,
            favorite: false,
            title,
            fields: Vec::new(),
            urls,
            notes,
            custom_label,
            pending: false,
            problem: None,
        };
        editor.load(entry.unwrap_or_else(|| Entry::new(Kind::Login)), cx);
        editor
    }

    fn move_to(&mut self, vault: SharedString, cx: &mut Context<Self>) {
        let draft = self.collect(cx);
        let Some(place) = self.place.as_ref().filter(|_| !self.pending) else { return };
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

    fn watch(input: &Entity<TextInput>, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        input.update(cx, |field, _| {
            field.on_change(move |_, cx| {
                touch(cx);
                let _ = this.update(cx, |_, cx| cx.notify());
            })
        });
    }

    fn input_for(field: &Field, cx: &mut Context<Self>) -> Entity<TextInput> {
        let value = field.value.clone();
        let kind = field.kind;
        let input = cx.new(|cx| {
            let mut input = TextInput::new(cx);
            input = match kind {
                FieldKind::Hidden => input.secret().mono(),
                FieldKind::Totp => input.placeholder("Setup key or otpauth:// link").mono(),
                FieldKind::Multiline => input.rows(3),
                FieldKind::Text => input,
            };
            input.set_value(value, cx);
            input
        });
        Self::watch(&input, cx);
        input
    }

    fn load(&mut self, entry: Entry, cx: &mut Context<Self>) {
        self.kind = entry.kind;
        self.favorite = entry.favorite;
        self.title.update(cx, |f, cx| f.set_value(entry.title.clone(), cx));
        self.urls.update(cx, |f, cx| f.set_value(entry.urls.join("\n"), cx));
        self.notes.update(cx, |f, cx| f.set_value(entry.notes.clone(), cx));
        self.fields = entry
            .fields
            .iter()
            .map(|field| FieldInput {
                field: field.clone(),
                input: Self::input_for(field, cx),
            })
            .collect();
    }

    fn switch_kind(&mut self, kind: Kind, cx: &mut Context<Self>) {
        if self.kind == kind {
            return;
        }
        let mut entry = self.collect(cx);
        let mut fields = kind.template();
        for field in &mut fields {
            if let Some(old) = entry.fields.iter().find(|f| f.key == field.key) {
                field.value = old.value.clone();
            }
        }
        fields.extend(entry.fields.into_iter().filter(|f| f.key.starts_with("custom-") && !f.value.is_empty()));
        entry.fields = fields;
        entry.kind = kind;
        self.load(entry, cx);
        cx.notify();
    }

    fn collect(&self, cx: &gpui::App) -> Entry {
        let mut entry = self.old.clone().unwrap_or_default();
        entry.kind = self.kind;
        entry.favorite = self.favorite;
        entry.title = self.title.read(cx).value().trim().to_owned();
        entry.urls = self
            .urls
            .read(cx)
            .value()
            .lines()
            .map(|line| line.trim().to_owned())
            .filter(|line| !line.is_empty())
            .collect();
        entry.notes = self.notes.read(cx).value().to_owned();
        entry.fields = self
            .fields
            .iter()
            .map(|f| Field {
                value: f.input.read(cx).value().to_owned(),
                ..f.field.clone()
            })
            .collect();
        entry
    }

    fn add_field(&mut self, hidden: bool, cx: &mut Context<Self>) {
        let name = self.custom_label.read(cx).value().trim().to_owned();
        if name.is_empty() {
            return;
        }
        let n = self.fields.iter().filter(|f| f.field.key.starts_with("custom-")).count() + 1;
        let field = Field {
            key: format!("custom-{n}-{}", now()),
            label: name,
            value: String::new(),
            kind: if hidden { FieldKind::Hidden } else { FieldKind::Text },
        };
        let input = Self::input_for(&field, cx);
        self.fields.push(FieldInput { field, input });
        self.custom_label.update(cx, |f, cx| f.clear(cx));
        cx.notify();
    }

    fn generate(&mut self, index: usize, cx: &mut Context<Self>) {
        let Ok(made) = generate::password(generate::Options::default()) else {
            return;
        };
        if let Some(field) = self.fields.get(index) {
            field.input.update(cx, |f, cx| {
                f.set_secret(false, cx);
                f.set_value(made, cx);
            });
        }
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let mut entry = self.collect(cx);
        if entry.title.is_empty() || self.pending {
            return;
        }
        if let Some(field) = entry.fields.iter().find(|f| f.kind == FieldKind::Totp && !f.value.trim().is_empty())
            && Totp::parse(&field.value).is_none()
        {
            self.problem = Some("That one-time code setup key isn't valid. Paste the key or the otpauth:// link the site shows.".into());
            cx.notify();
            return;
        }
        let at = now();
        if let Some(old) = &self.old {
            entry.remember(old, at);
        } else {
            entry.created_at = at;
        }
        entry.updated_at = at;
        touch(cx);
        let (api, opened, id, pane) = (
            cx.global::<Session>().api.clone(),
            self.opened.clone(),
            self.id.clone(),
            self.pane.clone(),
        );
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = api.save_entry(&opened, id.as_deref(), &entry).await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match result {
                    Ok(_) => {
                        if let Some(place) = &this.place {
                            place.saved(cx);
                        }
                        let _ = pane.update(cx, |pane, cx| pane.reopen(cx));
                        cx.emit(DismissEvent);
                    }
                    Err(error) => this.problem = Some(text(&error)),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl EventEmitter<DismissEvent> for EntryEditor {}

impl Render for EntryEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let ready = !self.pending && !self.title.read(cx).value().trim().is_empty();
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
        let mut body = div().flex().flex_col().gap_4().children(place);
        if self.old.is_none() {
            let mut kinds = div().flex().flex_wrap().gap_2();
            for kind in Kind::ALL {
                let on = self.kind == kind;
                kinds = kinds.child(
                    button(SharedString::from(format!("kind-{}", kind.label())), "", if on { Variant::Primary } else { Variant::Outline }, Size::Small, &theme)
                        .child(icon(kind.icon()).size(px(12.)).text_color(if on { Color::WHITE } else { theme.mist }))
                        .child(kind.label())
                        .on_click(cx.listener(move |this, _, _, cx| this.switch_kind(kind, cx))),
                );
            }
            body = body.child(kinds);
        }
        body = body.child(div().flex().flex_col().gap(px(6.)).child(label("Title", &theme)).child(self.title.clone()));
        for (index, field) in self.fields.iter().enumerate() {
            let mut line = div().flex().gap_2().child(div().flex_1().min_w_0().child(field.input.clone()));
            if field.field.kind == FieldKind::Hidden && matches!(field.field.key.as_str(), "password" | "passphrase" | "pin") || field.field.key.starts_with("custom-") && field.field.kind == FieldKind::Hidden {
                line = line.child(
                    icon_button(SharedString::from(format!("generate-{index}")), "wand-magic-sparkles", &theme)
                        .on_click(cx.listener(move |this, _, _, cx| this.generate(index, cx))),
                );
            }
            body = body.child(div().flex().flex_col().gap(px(6.)).child(label(field.field.label.clone(), &theme)).child(line));
        }
        if self.kind == Kind::Login {
            body = body.child(div().flex().flex_col().gap(px(6.)).child(label("Websites", &theme)).child(self.urls.clone()));
        }
        body = body.child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(label(if self.kind == Kind::Note { "Note" } else { "Notes" }, &theme))
                .child(self.notes.clone()),
        );
        let has_label = !self.custom_label.read(cx).value().trim().is_empty();
        body = body.child(
            div()
                .flex()
                .gap_2()
                .items_center()
                .child(div().flex_1().min_w_0().child(self.custom_label.clone()))
                .child(
                    button("add-text", "Add field", Variant::Outline, Size::Small, &theme)
                        .disabled(!has_label)
                        .when(has_label, |el| el.on_click(cx.listener(|this, _, _, cx| this.add_field(false, cx)))),
                )
                .child(
                    button("add-hidden", "Add hidden field", Variant::Outline, Size::Small, &theme)
                        .disabled(!has_label)
                        .when(has_label, |el| el.on_click(cx.listener(|this, _, _, cx| this.add_field(true, cx)))),
                ),
        );
        let favorite = self.favorite;
        body = body.child(
            div()
                .id("favorite")
                .flex()
                .items_center()
                .gap_2()
                .cursor_pointer()
                .text_size(px(14.))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.favorite = !this.favorite;
                    cx.notify();
                }))
                .child(icon(if favorite { "solid-star" } else { "star" }).size(px(12.)).text_color(if favorite { theme.primary } else { theme.mist }))
                .child(if favorite { "Pinned to the top" } else { "Pin to the top" }),
        );
        let title = if self.old.is_some() { "Edit secret" } else { "New secret" };
        let about = if self.opened.vault.members.len() > 1 {
            format!("Everyone {} is shared with can open it.", self.opened.vault.title)
        } else {
            "Only you can open it.".to_owned()
        };
        form(title, about, &theme)
            .child(body.children(self.problem.clone().map(|p| problem(p, &theme))))
            .child(dialog::footer([
                button("cancel", "Cancel", Variant::Ghost, Size::Default, &theme)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
                    .into_any_element(),
                button("save", if self.pending { "Saving…" } else { "Save" }, Variant::Primary, Size::Default, &theme)
                    .disabled(!ready)
                    .when(ready, |el| el.on_click(cx.listener(|this, _, _, cx| this.save(cx))))
                    .into_any_element(),
            ]))
    }
}

pub struct KeyringPage {
    pane: WeakEntity<LockedPane>,
    view: KeyringView,
    password: Entity<TextInput>,
    confirm: Entity<TextInput>,
    pending: bool,
    problem: Option<SharedString>,
    done: Option<SharedString>,
}

impl KeyringPage {
    pub fn new(pane: WeakEntity<LockedPane>, view: KeyringView, cx: &mut Context<Self>) -> Self {
        let password = cx.new(|cx| TextInput::new(cx).placeholder("New password").secret());
        let confirm = cx.new(|cx| TextInput::new(cx).placeholder("Type it again").secret());
        for input in [&password, &confirm] {
            let this = cx.entity().downgrade();
            input.update(cx, |field, _| {
                field.on_change(move |_, cx| {
                    let _ = this.update(cx, |_, cx| cx.notify());
                })
            });
        }
        Self {
            pane,
            view,
            password,
            confirm,
            pending: false,
            problem: None,
            done: None,
        }
    }

    fn run<F>(
        &mut self,
        done: &'static str,
        cx: &mut Context<Self>,
        work: impl FnOnce(api::Api, Option<Unlocked>) -> F + Send + 'static,
    ) where
        F: std::future::Future<Output = api::Result<()>> + Send + 'static,
    {
        let (api, keys) = (cx.global::<Session>().api.clone(), unlocked(cx));
        self.pending = true;
        self.problem = None;
        self.done = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(work(api, keys)).await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match result {
                    Ok(()) => {
                        this.done = Some(done.into());
                        this.password.update(cx, |f, cx| f.clear(cx));
                        this.confirm.update(cx, |f, cx| f.clear(cx));
                        let _ = this.pane.update(cx, |pane, cx| pane.load(cx));
                    }
                    Err(error) => this.problem = Some(text(&error)),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl EventEmitter<DismissEvent> for KeyringPage {}

impl Render for KeyringPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let keyring = self.view.keyring.as_ref();
        let has_password = keyring.is_some_and(|k| k.password.is_some());
        let has_cloud = keyring.is_some_and(|k| k.cloud.is_some());
        let password = self.password.read(cx).value().to_owned();
        let confirm = self.confirm.read(cx).value().to_owned();
        let ready = !self.pending && password_problem(&password, &confirm).is_none();
        let mut body = div().flex().flex_col().gap_5();
        if crate::place::desktop() {
            body = body.child(hint(
                "Your keyring opens with your sign-in password, and follows it when you change it.",
                &theme,
            ));
        } else {
        body = body.child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(label(if has_password { "Change password" } else { "Add a password" }, &theme))
                .child(self.password.clone())
                .child(self.confirm.clone())
                .child(
                    div().flex().gap_2().child(
                        button("set-password", "Save password", Variant::Primary, Size::Small, &theme)
                            .disabled(!ready)
                            .when(ready, |el| {
                                el.on_click(cx.listener(move |this, _, _, cx| {
                                    let password = password.clone();
                                    this.run("Password saved.", cx, move |api, keys| async move {
                                        let keys = keys.ok_or_else(|| api::ApiError::new("Unlock your keyring first.".to_owned()))?;
                                        api.set_keyring_password(&keys, &password).await
                                    });
                                }))
                            }),
                    )
                    .when(has_password && has_cloud, |el| {
                        el.child(
                            button("drop-password", "Remove password", Variant::Ghost, Size::Small, &theme)
                                .disabled(self.pending)
                                .when(!self.pending, |el| {
                                    el.on_click(cx.listener(|this, _, _, cx| {
                                        this.run("Password removed. Unlock with innaticalID from now on.", cx, move |api, _| async move {
                                            api.remove_keyring_password().await
                                        });
                                    }))
                                }),
                        )
                    }),
                ),
        );
        }
        if self.view.linked && !has_cloud {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap_2()
                    .child(label("innaticalID unlock", &theme))
                    .child(hint("Unlock your keyring by approving it in innaticalID. innaticalID only passes your key along, encrypted, and can't read it.", &theme))
                    .child(
                        button("cloud-on", "Turn on", Variant::Outline, Size::Small, &theme)
                            .disabled(self.pending)
                            .when(!self.pending, |el| {
                                el.on_click(cx.listener(|this, _, _, cx| {
                                    this.run("innaticalID unlock is on.", cx, move |api, keys| async move {
                                        let keys = keys.ok_or_else(|| api::ApiError::new("Unlock your keyring first.".to_owned()))?;
                                        api.enable_cloud_unlock(&keys).await
                                    });
                                }))
                            }),
                    ),
            );
        }
        let pane = self.pane.clone();
        body = body.child(
            div()
                .flex()
                .flex_col()
                .items_start()
                .gap_2()
                .child(label("Start over", &theme))
                .child(hint("Deletes your keyring and your personal vault. Shared vaults stay with the people they're shared with.", &theme))
                .child(dialog::confirm_button(
                    "reset-keyring",
                    "Reset keyring",
                    "Reset your keyring?",
                    "Everything in your personal vault is deleted, and you lose access to shared locked vaults until someone shares them again. This can't be undone.",
                    self.pending,
                    &theme,
                    move |cx| {
                        let api = cx.global::<Session>().api.clone();
                        let pane = pane.clone();
                        cx.spawn(async move |cx| {
                            let _ = api.reset_keyring().await;
                            cx.update(|cx| {
                                let _ = pane.update(cx, |pane, cx| {
                                    pane.lock(cx);
                                    pane.load(cx);
                                });
                            });
                        })
                        .detach();
                    },
                )),
        );
        form("Keyring", "Your keyring opens your locked vaults.", &theme)
            .child(
                body.children(self.done.clone().map(|d| hint(d, &theme)))
                    .children(self.problem.clone().map(|p| problem(p, &theme))),
            )
            .child(dialog::footer([button("close", "Done", Variant::Primary, Size::Default, &theme)
                .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
                .into_any_element()]))
    }
}
