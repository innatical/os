use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use api::{
    passwords::{CloudUnlock, Entry, Field, FieldKind, Kind, KeyringView, LockedVault, Opened, Unlocked, host},
    seal::{Keys, generate, totp::Totp},
};
use gpui::{
    AnyElement, AppContext, Context, DismissEvent, Entity, EventEmitter, FontWeight,
    InteractiveElement, IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Task,
    WeakEntity, Window, div, prelude::FluentBuilder, px,
};
use web_time::{Instant, SystemTime, UNIX_EPOCH};

use super::{
    secrets::{Place, Secrets, Showing},
    sidebar,
    vault::{self, Clip, Content, Header, Scrolls, Trouble, Value},
};
use crate::{
    color::Color,
    confirm, dialog,
    errors::error_text,
    format::day,
    parts::{link, problem},
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, icon, icon_button},
};

const IDLE_LOCK: Duration = Duration::from_secs(15 * 60);
const DESKTOP_IDLE_LOCK: Duration = Duration::from_secs(5 * 60);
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

pub fn touch(cx: &mut gpui::App) {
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
    picked: Option<String>,
    scrolls: Scrolls,
    revealed: HashSet<String>,
    /// Whether the list only has logins with a weak or reused password.
    troubled: bool,
    /// Whether a one-time code is showing, which changes by itself.
    counting: Cell<bool>,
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
            picked: None,
            scrolls: Scrolls::default(),
            revealed: HashSet::new(),
            troubled: false,
            counting: Cell::new(false),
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
        self.picked = None;
        self.scrolls.to_top();
        self.revealed.clear();
        self.troubled = false;
        if self.open != name {
            self.open = name.to_owned();
            self.problem = None;
            self.open_current(cx);
        }
        cx.notify();
    }

    fn pick(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        touch(cx);
        self.revealed.clear();
        self.picked = id;
        self.scrolls.page.set_offset(Default::default());
        let owner = self.secrets.entity_id();
        if sidebar::stacked(owner, cx) {
            sidebar::to_top(owner, cx);
        }
        cx.notify();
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
        if self.counting.get() {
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
        self.picked = None;
        self.revealed.clear();
        self.troubled = false;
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
                this.picked = None;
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
        let about = if view.linked {
            "It opens your vaults with innaticalID. Add a password too, in case innaticalID isn't reachable."
        } else {
            "It opens your vaults with a password only you know. Nobody can reset it, so if you forget it, everything in them is gone."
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
            .child(form)
            .into_any_element()
    }

    fn unlock_gate(&self, view: &KeyringView, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let keyring = view.keyring.as_ref().expect("unlock needs a keyring");
        let mut card = gate("lock", "Your keyring is locked", theme);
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

    fn field_row(&self, item: &str, field: &Field, theme: &Theme, cx: &mut Context<Self>) -> Option<Value> {
        if field.value.is_empty() {
            return None;
        }
        let reveal_id = format!("{item}:{}", field.key);
        let revealed = self.revealed.contains(&reveal_id);
        let (shown, copy, extra): (SharedString, String, Option<SharedString>) = match field.kind {
            FieldKind::Totp => match Totp::parse(&field.value) {
                Some(totp) => {
                    self.counting.set(true);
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
        let mut actions = Vec::new();
        if hidden {
            let id = reveal_id.clone();
            actions.push(
                icon_button(SharedString::from(format!("reveal-{reveal_id}")), if revealed { "eye-slash" } else { "eye" }, theme)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        touch(cx);
                        if !this.revealed.remove(&id) {
                            this.revealed.insert(id.clone());
                        }
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        Some(Value {
            id: reveal_id.into(),
            label: field.label.clone().into(),
            shown,
            mono,
            large: field.kind == FieldKind::Totp && !copy.is_empty(),
            whole: field.kind == FieldKind::Multiline || (hidden && revealed),
            extra,
            copy: (!copy.is_empty()).then(|| Clip { value: copy, secret: hidden || field.kind == FieldKind::Totp }),
            actions,
        })
    }

    fn details(&self, id: &str, entry: &Entry, trouble: Option<&Trouble>, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut values: Vec<Value> = entry.fields.iter().filter_map(|field| self.field_row(id, field, theme, cx)).collect();
        for (n, url) in entry.urls.iter().enumerate() {
            let target = if url.contains("://") { url.clone() } else { format!("https://{url}") };
            let visit = icon_button(SharedString::from(format!("visit-{id}-{n}")), "arrow-up-right-from-square", theme)
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    cx.open_url(&target);
                })
                .into_any_element();
            values.push(Value {
                id: format!("{id}:url-{n}").into(),
                label: "Website".into(),
                shown: host(url).into(),
                copy: Some(Clip { value: url.clone(), secret: false }),
                actions: vec![visit],
                ..Value::default()
            });
        }
        if !entry.notes.is_empty() {
            values.push(Value {
                id: format!("{id}:notes").into(),
                label: if entry.kind == Kind::Note { "Note" } else { "Notes" }.into(),
                shown: entry.notes.clone().into(),
                whole: true,
                copy: Some(Clip { value: entry.notes.clone(), secret: false }),
                ..Value::default()
            });
        }
        let (edit, fix, gone) = (id.to_owned(), id.to_owned(), id.to_owned());
        let actions = vec![
            button(SharedString::from(format!("edit-{id}")), "Edit", Variant::Outline, Size::Small, theme)
                .on_click(cx.listener(move |this, _, _, cx| this.edit(edit.clone(), cx)))
                .into_any_element(),
            {
                let this = cx.entity().downgrade();
                confirm::typed_button(
                    format!("delete-{id}"),
                    "Delete",
                    format!("Delete {}?", entry.title),
                    "It's deleted for everyone who can open this vault. This can't be undone.",
                    entry.title.clone(),
                    self.pending,
                    theme,
                    move |cx| {
                        let id = gone.clone();
                        let _ = this.update(cx, |this, cx| this.delete(id, cx));
                    },
                )
            },
        ];
        let about = match entry.updated_at {
            0 => entry.kind.label().to_owned(),
            at => format!("{} · Changed {}", entry.kind.label(), day(at)),
        };
        let mut detail = vault::detail(entry.kind.icon(), entry.title.clone(), about, false, actions, theme);
        if let Some(trouble) = trouble {
            let change = button(SharedString::from(format!("fix-{id}")), "Change it", Variant::Outline, Size::Small, theme)
                .on_click(cx.listener(move |this, _, _, cx| this.edit(fix.clone(), cx)))
                .into_any_element();
            detail = detail.child(vault::warning(trouble.text(),Some(change), theme));
        }
        if !values.is_empty() {
            detail = detail.child(vault::fields(values, theme, cx));
        }
        if !entry.history.is_empty() {
            let past = entry.history.iter().take(5).enumerate().map(|(n, past)| Value {
                id: format!("{id}:past-{n}").into(),
                label: format!("{} until {}", past.label, day(past.until)).into(),
                shown: "••••••••••••".into(),
                mono: true,
                copy: Some(Clip { value: past.value.clone(), secret: true }),
                ..Value::default()
            });
            detail = detail
                .child(div().mt_2().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child("Earlier values"))
                .child(vault::fields(past.collect(), theme, cx));
        }
        detail.into_any_element()
    }

    /// The entries in a vault next to the one that's picked, or only one of the two when there's no space for both.
    fn opened_list(&self, mut header: Header, vault: &LockedVault, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let owner = self.secrets.entity_id();
        let trouble = self.problem.clone().map(|p| problem(p, theme).into_any_element());
        let page = |header: Header, content: Content, cx: &gpui::App| {
            vault::page(owner, Some(header), trouble, content, &self.scrolls, theme, cx)
        };
        let opened = match self.opened.get(&vault.id) {
            None => return page(header, Content::Page(hint("Opening…", theme).into_any_element()), cx),
            Some(Err(trouble)) => {
                return page(header, Content::Page(problem(trouble.clone(), theme).into_any_element()), cx);
            }
            Some(Ok(opened)) => opened,
        };
        let query = self.search.read(cx).value().to_owned();
        let troubles = vault::troubles(&opened.entries);
        let troubled = self.troubled && !troubles.is_empty();
        let shown: Vec<&(String, Entry)> = opened
            .entries
            .iter()
            .filter(|(id, e)| e.matches(&query) && (!troubled || troubles.contains_key(id)))
            .collect();
        let wide = vault::side_by_side(owner, cx);
        let picked = shown.iter().find(|(id, _)| self.picked.as_ref() == Some(id)).or(shown.first().filter(|_| wide)).copied();
        if let Some((id, entry)) = picked.filter(|_| !wide) {
            let name = if vault.personal { "Personal".to_owned() } else { vault.title.clone() };
            let content = div()
                .flex()
                .flex_col()
                .gap_4()
                .child(link("back", format!("‹ {name}"), theme).on_click(cx.listener(|this, _, _, cx| this.pick(None, cx))))
                .child(self.details(id, entry, troubles.get(id), theme, cx))
                .into_any_element();
            return vault::page(owner, None, None, Content::Page(content), &self.scrolls, theme, cx);
        }
        if !troubles.is_empty() {
            let text = if troubled { "Show all".to_owned() } else { format!("{} to change", troubles.len()) };
            let filter = button("troubled", "", Variant::Outline, Size::Small, theme)
                .when(!troubled, |el| {
                    let amber = super::deploy::amber_text(theme);
                    el.text_color(amber).child(icon("triangle-exclamation").size(px(12.)).text_color(amber))
                })
                .child(text)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.troubled = !this.troubled;
                    this.pick(None, cx);
                }));
            header.actions.insert(0, filter.into_any_element());
        }
        if shown.is_empty() {
            let text = if query.trim().is_empty() { "Nothing here yet." } else { "Nothing matches." };
            let empty = centered(hint(text, theme).into_any_element()).into_any_element();
            return page(header, Content::Page(empty), cx);
        }
        let current = picked.map(|(id, _)| id.clone());
        let mut list = div();
        for (id, entry) in &shown {
            let item = vault::Item {
                id: format!("entry-{id}").into(),
                glyph: entry.kind.icon(),
                title: entry.title.clone().into(),
                about: entry.subtitle().into(),
                pinned: entry.favorite,
                mono: false,
                flagged: troubles.contains_key(id),
                warning: None,
            };
            let id = id.clone();
            list = list.child(
                vault::item(item, current.as_ref() == Some(&id), theme)
                    .on_click(cx.listener(move |this, _, _, cx| this.pick(Some(id.clone()), cx))),
            );
        }
        let details = picked.map(|(id, entry)| self.details(id, entry, troubles.get(id), theme, cx));
        page(header, Content::List(list, details), cx)
    }

    /// `named` vaults keep their header while locked, for its buttons.
    pub fn body(&self, header: Header, named: bool, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        self.counting.set(false);
        let gate = match &self.keyring {
            Some(Ok(view)) if crate::place::desktop() && unlocked(cx).is_none() => {
                Some(self.desktop_gate(view, theme, cx))
            }
            Some(Ok(view)) if view.keyring.is_none() => Some(self.setup_gate(view, theme, cx)),
            Some(Ok(view)) if unlocked(cx).is_none() => Some(self.unlock_gate(view, theme, cx)),
            _ => None,
        };
        let (header, content) = match (gate, &self.keyring, self.current()) {
            (Some(gate), ..) => (Some(header).filter(|_| named), centered(gate).into_any_element()),
            (None, Some(Err(trouble)), _) => (Some(header), problem(trouble.clone(), theme).into_any_element()),
            (None, Some(Ok(_)), Some(vault)) => return self.opened_list(header, &vault, theme, cx),
            _ => (Some(header), hint("Loading…", theme).into_any_element()),
        };
        vault::page(self.secrets.entity_id(), header, None, Content::Page(content), &self.scrolls, theme, cx)
    }

    /// How many entries a vault has.
    pub fn count(&self, vault: &LockedVault) -> usize {
        match self.opened.get(&vault.id) {
            Some(Ok(opened)) => opened.entries.len(),
            _ => vault.items,
        }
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
                    Ok(id) => {
                        if let Some(place) = &this.place {
                            place.saved(cx);
                        }
                        let _ = pane.update(cx, |pane, cx| {
                            pane.picked = Some(id);
                            pane.reopen(cx);
                        });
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
        let mut body = div().flex().flex_col().gap_4();
        if self.old.is_none() {
            let mut kinds = div().flex().flex_wrap().gap(px(5.));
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
        body = body.children(place).child(div().flex().flex_col().gap(px(6.)).child(label("Title", &theme)).child(self.title.clone()));
        for (index, field) in self.fields.iter().enumerate() {
            let mut line = div().flex().items_center().gap_2().child(div().flex_1().min_w_0().child(field.input.clone()));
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
        if !crate::place::desktop() {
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
                                    el.on_click(cx.listener(|_, _, _, cx| {
                                        let this = cx.entity().downgrade();
                                        dialog::confirm(
                                            "Remove your keyring password?",
                                            "Only innaticalID can unlock your keyring from then on.",
                                            "Remove password",
                                            move |_, cx| {
                                                let _ = this.update(cx, |this, cx| {
                                                    this.run("Password removed. Unlock with innaticalID from now on.", cx, move |api, _| async move {
                                                        api.remove_keyring_password().await
                                                    })
                                                });
                                            },
                                            cx,
                                        );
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
                .child(confirm::typed_button(
                    "reset-keyring",
                    "Reset keyring",
                    "Reset your keyring?",
                    "Everything in your personal vault is deleted, and you lose access to shared locked vaults until someone shares them again. This can't be undone.",
                    "keyring",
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
        let about = crate::place::pick(
            "It opens your vaults on this device. The server can't read what's in them, and they lock after 15 minutes without use.",
            "It opens your vaults with your sign-in password. They lock when you close Secrets, lock the screen or leave it for 5 minutes.",
        );
        form("Keyring", about, &theme)
            .child(
                body.children(self.done.clone().map(|d| hint(d, &theme)))
                    .children(self.problem.clone().map(|p| problem(p, &theme))),
            )
            .child(dialog::footer([button("close", "Done", Variant::Primary, Size::Default, &theme)
                .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
                .into_any_element()]))
    }
}
