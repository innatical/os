use std::time::Duration;

use api::{ApiError, DiskEncryption, Machine, MachineChange, System};
use gpui::{
    AnyElement, App, AppContext, ClipboardItem, Context, Entity, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window,
    div, prelude::FluentBuilder, px,
};

use serde::Deserialize;

use super::kit::{ask, setting};
use crate::{
    dialog,
    errors::error_text,
    format,
    parts::{display, facts, meter, pending, problem, section, tabular},
    select::Select,
    session::Session,
    theme::Theme,
    welcome::{KEYBOARDS, hostname, recovery_words},
    widgets::{Size, TextInput, Variant, button, icon, switch},
};

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Primary {
    Super,
    Ctrl,
}

#[derive(Deserialize, Clone, Copy)]
struct Keys {
    primary: Primary,
    clipboard_history: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    About,
    Time,
    Keyboard,
}

pub struct Computer {
    pub page: Page,
    machine: Option<Result<Machine, ApiError>>,
    system: Option<Result<System, ApiError>>,
    name: Entity<TextInput>,
    zone_search: Entity<TextInput>,
    trial: Entity<TextInput>,
    keyboard_open: bool,
    pending: bool,
    problem: Option<SharedString>,
    /// The desktop's shortcut key and clipboard settings, when running on the desktop.
    keys: Option<Result<Keys, String>>,
    cleared: bool,
    encryption: Option<DiskEncryption>,
    replacing: bool,
}

impl Computer {
    pub fn new(page: Page, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| TextInput::new(cx).placeholder("innos-pc"));
        let zone_search = cx.new(|cx| {
            TextInput::new(cx)
                .placeholder("Search cities")
                .leading("magnifying-glass")
        });
        let trial = cx.new(|cx| TextInput::new(cx).placeholder("Type here to try your keyboard"));
        cx.observe(&name, |_, _, cx| cx.notify()).detach();
        cx.observe(&zone_search, |_, _, cx| cx.notify()).detach();
        let this = cx.entity().downgrade();
        name.update(cx, |input, _| {
            input.on_submit(move |_, cx| {
                let _ = this.update(cx, |this, cx| this.rename(cx));
            });
        });
        crate::sync::on(&["machine", "disk"], cx, |this, cx| this.reload(cx));
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let (machine, system) = futures::join!(api.machine(), api.system());
            let _ = this.update(cx, |this: &mut Self, cx| {
                if let Ok(machine) = &machine {
                    let current = machine.hostname.clone();
                    this.name
                        .update(cx, |input, cx| input.set_value(current, cx));
                }
                this.machine = Some(machine);
                this.system = Some(system);
                cx.notify();
            });
        })
        .detach();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(10))
                    .await;
                if this
                    .update(cx, |this, cx| {
                        if this.page == Page::Time {
                            cx.notify()
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let encryption = api.disk_encryption().await.ok();
            let _ = this.update(cx, |this: &mut Self, cx| {
                this.encryption = encryption;
                cx.notify();
            });
        })
        .detach();
        if crate::compositor::present(cx) {
            ask(serde_json::json!({ "type": "keys" }), cx, |this: &mut Self, keys, _| {
                this.keys = Some(keys);
            });
        }
        Self {
            page,
            machine: None,
            system: None,
            name,
            zone_search,
            trial,
            keyboard_open: false,
            pending: false,
            problem: None,
            keys: None,
            cleared: false,
            encryption: None,
            replacing: false,
        }
    }

    fn save(&mut self, change: MachineChange, cx: &mut Context<Self>) {
        if self.pending {
            return;
        }
        let api = cx.global::<Session>().api.clone();
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = api.set_machine(&change).await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match result {
                    Ok(()) => {
                        if let Some(Ok(machine)) = &mut this.machine {
                            if let Some(zone) = change.timezone {
                                machine.timezone = zone;
                            }
                            if let Some(name) = change.hostname {
                                machine.hostname = name;
                            }
                            if let Some(layout) = change.keyboard {
                                machine.keyboard = layout;
                            }
                        }
                    }
                    Err(error) => this.problem = Some(error_text(&error).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let (machine, encryption) = futures::join!(api.machine(), api.disk_encryption());
            let _ = this.update(cx, |this: &mut Self, cx| {
                if let (Ok(fresh), Some(old)) = (&machine, this.current())
                    && this.name.read(cx).value() == old.hostname
                {
                    let current = fresh.hostname.clone();
                    this.name.update(cx, |input, cx| input.set_value(current, cx));
                }
                if machine.is_ok() {
                    this.machine = Some(machine);
                }
                if let Ok(encryption) = encryption {
                    this.encryption = Some(encryption);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn rename(&mut self, cx: &mut Context<Self>) {
        let name = hostname(self.name.read(cx).value());
        self.name
            .update(cx, |input, cx| input.set_value(name.clone(), cx));
        if self.current().is_some_and(|m| m.hostname != name) {
            self.save(
                MachineChange {
                    hostname: Some(name),
                    ..Default::default()
                },
                cx,
            );
        }
    }

    fn pick_zone(&mut self, zone: String, cx: &mut Context<Self>) {
        self.zone_search.update(cx, |input, cx| input.clear(cx));
        self.save(
            MachineChange {
                timezone: Some(zone),
                ..Default::default()
            },
            cx,
        );
    }

    fn set_keys(&mut self, change: serde_json::Value, cx: &mut Context<Self>) {
        let Some(Ok(keys)) = &mut self.keys else { return };
        if let Some(primary) = change.get("primary").and_then(|p| serde_json::from_value(p.clone()).ok()) {
            keys.primary = primary;
        }
        if let Some(on) = change.get("clipboard_history").and_then(serde_json::Value::as_bool) {
            keys.clipboard_history = on;
        }
        let mut body = change;
        body["type"] = "set_keys".into();
        cx.notify();
        ask(body, cx, |this: &mut Self, result: Result<serde_json::Value, String>, _| {
            if let Err(error) = result {
                this.keys = Some(Err(error));
            }
        });
    }

    fn primary_choice(
        &self,
        primary: Primary,
        current: Primary,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected = primary == current;
        let (id, cap, title, held) = match primary {
            Primary::Super => ("primary-super", crate::super_key(), "Super/Win key", super_held()),
            Primary::Ctrl => ("primary-ctrl", "Ctrl", "Ctrl", "Ctrl+".to_owned()),
        };
        let like = if primary == Primary::Super { "Like a Mac" } else { "Like Windows" };
        let detail = format!("{like}: {held}C copies, {held}V pastes, {held}X cuts and {held}A selects all.");
        let hover = theme.foreground.alpha(0.3);
        let value = if primary == Primary::Super { "super" } else { "ctrl" };
        div()
            .id(id)
            .flex()
            .flex_1()
            .min_w_0()
            .flex_col()
            .gap_3()
            .p_4()
            .rounded(px(16.))
            .border_1()
            .bg(theme.raised)
            .border_color(if selected { theme.primary } else { theme.raised })
            .when(!selected, |el| el.cursor_pointer().hover(move |s| s.border_color(hover)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.set_keys(serde_json::json!({ "primary": value }), cx)
            }))
            .child(
                div()
                    .flex()
                    .h(px(44.))
                    .min_w(px(44.))
                    .px_3()
                    .items_center()
                    .justify_center()
                    .self_start()
                    .rounded(px(10.))
                    .border_1()
                    .border_b_4()
                    .border_color(theme.foreground.alpha(0.12))
                    .bg(theme.background)
                    .text_size(px(if cap == "⌘" { 20. } else { 15. }))
                    .font_weight(FontWeight::MEDIUM)
                    .child(cap),
            )
            .child(
                div()
                    .min_w_0()
                    .text_size(px(14.))
                    .child(div().font_weight(FontWeight::MEDIUM).child(title))
                    .child(div().text_color(theme.mist).child(detail)),
            )
    }

    fn shortcuts(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let keys = match self.keys.as_ref()? {
            Ok(keys) => *keys,
            Err(error) => return Some(problem(error.clone(), theme).into_any_element()),
        };
        let history = switch("clipboard-history", keys.clipboard_history, false, theme).on_click(cx.listener(
            |this, _, _, cx| {
                let on = this.keys.as_ref().and_then(|k| k.as_ref().ok()).is_some_and(|k| !k.clipboard_history);
                this.cleared = false;
                this.set_keys(serde_json::json!({ "clipboard_history": on }), cx)
            },
        ));
        let clear = button(
            "clipboard-clear",
            if self.cleared { "Cleared" } else { "Clear history" },
            Variant::Secondary,
            Size::Small,
            theme,
        )
        .when(!self.cleared, |el| {
            el.on_click(cx.listener(|this, _, _, cx| {
                this.cleared = true;
                crate::compositor::send(serde_json::json!({ "type": "clipboard_clear" }), cx);
                cx.notify();
            }))
        });
        let open = crate::shortcut("Alt V");
        let detail: SharedString = format!(
            "Press {open} to see what you've copied and copy it again. Passwords copied from password managers are never kept."
        )
        .into();
        let body = div()
            .flex()
            .flex_col()
            .gap_5()
            .max_w(px(560.))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_start()
                    .gap_6()
                    .text_size(px(14.))
                    .child(
                        div()
                            .min_w_0()
                            .child(div().font_weight(FontWeight::MEDIUM).child("Keep clipboard history"))
                            .child(div().text_color(theme.mist).child(detail)),
                    )
                    .child(history),
            )
            .child(div().flex().child(clear));
        Some(
            div()
                .flex()
                .flex_col()
                .gap_8()
                .child(section(
                    "Copy, paste and select all with",
                    None,
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .max_w(px(560.))
                        .child(
                            div()
                                .flex()
                                .gap_3()
                                .child(self.primary_choice(Primary::Super, keys.primary, theme, cx))
                                .child(self.primary_choice(Primary::Ctrl, keys.primary, theme, cx)),
                        )
                        .child(
                            div()
                                .text_size(px(13.))
                                .text_color(theme.mist)
                                .child(format!(
                                    "Every other shortcut keeps using Ctrl. In terminals, {held}C and {held}V still copy and paste, and Ctrl+C still stops what's running.",
                                    held = super_held(),
                                )),
                        ),
                ))
                .child(section("Clipboard", None, body))
                .into_any_element(),
        )
    }

    fn pick_keyboard(&mut self, layout: String, cx: &mut Context<Self>) {
        crate::compositor::send(
            serde_json::json!({ "type": "keyboard_layout", "layout": layout }),
            cx,
        );
        self.keyboard_open = false;
        self.save(
            MachineChange {
                keyboard: Some(layout),
                ..Default::default()
            },
            cx,
        );
    }

    fn ask_new_recovery_key(&mut self, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        dialog::confirm(
            "Make a new recovery key?",
            "The current recovery key stops working right away. Write down the new one before you close it.",
            "Make new key",
            move |_, cx| {
                let _ = this.update(cx, |this, cx| this.new_recovery_key(cx));
            },
            cx,
        );
    }

    fn new_recovery_key(&mut self, cx: &mut Context<Self>) {
        if self.replacing {
            return;
        }
        let api = cx.global::<Session>().api.clone();
        self.replacing = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = api.new_disk_recovery_key().await;
            let _ = this.update(cx, |this, cx| {
                this.replacing = false;
                match result {
                    Ok(key) => NewRecoveryKey::show(key, cx),
                    Err(error) => this.problem = Some(error_text(&error).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn encryption(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let encryption = self.encryption.filter(|e| e.encrypted)?;
        let body = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_size(px(14.))
                    .text_color(theme.mist)
                    .child(if encryption.password {
                        "The disk is encrypted and unlocks when someone types their sign-in password as the computer starts. The 8-word recovery key unlocks it too. Make a new one if you lost it or someone else has seen it."
                    } else if encryption.replaceable {
                        "The disk is encrypted and unlocks itself on this computer. If it ever can't, it asks for the 8-word recovery key. Make a new one if you lost it or someone else has seen it."
                    } else {
                        "The disk is encrypted and unlocks itself on this computer. It was installed before recovery keys could be replaced, so reinstall innaticalOS to get a new one."
                    }),
            )
            .when(encryption.replaceable, |el| {
                el.child(
                    div().flex().child(
                        button(
                            "new-recovery-key",
                            if self.replacing { "Making a new key…" } else { "New recovery key" },
                            Variant::Secondary,
                            Size::Default,
                            theme,
                        )
                        .when(self.replacing, |el| el.opacity(0.5))
                        .on_click(cx.listener(|this, _, _, cx| this.ask_new_recovery_key(cx))),
                    ),
                )
            });
        Some(section("Encryption", None, body).into_any_element())
    }

    fn current(&self) -> Option<&Machine> {
        self.machine.as_ref().and_then(|m| m.as_ref().ok())
    }

    fn unmanaged(theme: &Theme) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .px_4()
            .py_3()
            .rounded_2xl()
            .bg(theme.foreground.alpha(0.05))
            .text_size(px(14.))
            .text_color(theme.mist)
            .child(
                icon("lock")
                    .size(px(13.))
                    .flex_none()
                    .text_color(theme.mist),
            )
            .child("These settings can only be changed on an installed innaticalOS.")
    }

    fn about(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let machine = self.current();
        let system = self.system.as_ref().and_then(|s| s.as_ref().ok());
        let managed = machine.is_some_and(|m| m.managed);
        let shown_name = machine
            .map(|m| m.hostname.clone())
            .filter(|h| !h.is_empty())
            .or_else(|| system.and_then(|s| s.hostname.clone()))
            .unwrap_or_else(|| "This computer".into());
        let version = system.map(|s| s.version.clone()).unwrap_or_default();
        let hero = div()
            .flex()
            .items_center()
            .gap_4()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(64.))
                    .rounded(px(18.))
                    .bg(theme.primary.alpha(0.15))
                    .child(icon("laptop").size(px(28.)).text_color(theme.primary)),
            )
            .child(
                div()
                    .min_w_0()
                    .child(display(28., 34.).truncate().child(shown_name))
                    .child(div().text_color(theme.mist).child(if version.is_empty() {
                        "innaticalOS".to_owned()
                    } else {
                        format!("innaticalOS {version}")
                    })),
            );

        let typed = hostname(self.name.read(cx).value());
        let changed = machine.is_some_and(|m| m.hostname != typed);
        let rename = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(280.)).child(self.name.clone()))
                    .child(
                        button("rename", "Rename", Variant::Primary, Size::Default, theme)
                            .when(!changed || self.pending || !managed, |el| el.opacity(0.5))
                            .on_click(cx.listener(|this, _, _, cx| this.rename(cx))),
                    ),
            )
            .child(
                div()
                    .text_size(px(14.))
                    .text_color(theme.mist)
                    .child("Other devices on your network see this computer by this name."),
            );

        let details: AnyElement = match system {
            None if self.system.is_none() => {
                pending("about-loading", "Looking up this computer…", theme)
            }
            None => div().into_any_element(),
            Some(system) => {
                let mut rows = vec![
                    ("Version", system.version.clone()),
                    (
                        "Processor",
                        format!("{} cores, {}", system.cpu_cores, system.arch),
                    ),
                    ("Memory", format::bytes(system.memory.total as f64)),
                ];
                if let Some(os) = &system.os {
                    rows.insert(1, ("System", os.clone()));
                }
                rows.push(("Up for", format::uptime(system.uptime)));
                facts(rows, theme).into_any_element()
            }
        };

        let storage = system.and_then(|s| s.disk).map(|disk| {
            let free = disk.total.saturating_sub(disk.used);
            section(
                "Storage",
                None,
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .font_features(tabular())
                            .child(format!("{} used", format::bytes(disk.used as f64)))
                            .child(div().text_color(theme.mist).child(format!(
                                "{} free of {}",
                                format::bytes(free as f64),
                                format::bytes(disk.total as f64)
                            ))),
                    )
                    .child(meter(
                        "storage",
                        format::percent(disk.used, disk.total),
                        8.,
                        theme,
                    )),
            )
        });

        let trouble = self
            .problem
            .clone()
            .or_else(|| match (&self.machine, &self.system) {
                (_, Some(Err(error))) => Some(error_text(error).into()),
                _ => None,
            });

        div()
            .flex()
            .flex_col()
            .gap_8()
            .child(hero)
            .children(trouble.map(|p| problem(p, theme)))
            .when(machine.is_some() && !managed, |el| {
                el.child(Self::unmanaged(theme))
            })
            .when(machine.is_some(), |el| {
                el.child(section("Name", None, rename))
            })
            .child(section("Details", None, details))
            .children(storage)
            .children(self.encryption(theme, cx))
            .into_any_element()
    }

    fn time(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let clock24 = cx.global::<crate::prefs::Prefs>().look.clock24;
        let toggle = switch("clock24", clock24, false, theme)
            .on_click(|_, _, cx| crate::prefs::set_look(|look| look.clock24 = !look.clock24, cx));
        let format = div().max_w(px(560.)).child(setting(
            "24-hour time",
            Some("Show 14:00 instead of 2:00 PM."),
            toggle,
            theme,
        ));
        let Some(machine) = self.current() else {
            if self.machine.is_none() {
                return self.loading(theme);
            }
            return div()
                .flex()
                .flex_col()
                .gap_8()
                .child(Self::clock(&jiff::Zoned::now(), theme))
                .child(section("Format", None, format))
                .into_any_element();
        };
        let managed = machine.managed;
        let now = jiff::tz::TimeZone::get(&machine.timezone)
            .map(|tz| jiff::Timestamp::now().to_zoned(tz))
            .unwrap_or_else(|_| jiff::Zoned::now());
        let label = |zone: &str| zone.replace('_', " ").replace('/', " / ");
        let clock = Self::clock(&now, theme);

        let query = self
            .zone_search
            .read(cx)
            .value()
            .trim()
            .to_lowercase()
            .replace(' ', "_");
        let matches: Vec<String> = if query.is_empty() {
            Vec::new()
        } else {
            machine
                .timezones
                .iter()
                .filter(|z| z.to_lowercase().contains(&query))
                .take(6)
                .cloned()
                .collect()
        };
        let hover = theme.hover;
        let mut list = div().flex().flex_col().gap_1();
        for zone in matches {
            let current = zone == machine.timezone;
            let pick = zone.clone();
            list = list.child(
                div()
                    .id(SharedString::from(format!("zone-{zone}")))
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .py_2()
                    .rounded(px(12.))
                    .cursor_pointer()
                    .when(current, |el| el.bg(theme.primary.alpha(0.15)))
                    .when(!current, |el| el.hover(move |s| s.bg(hover)))
                    .child(div().truncate().child(label(&zone)))
                    .when(current, |el| {
                        el.child(icon("check").size(px(12.)).text_color(theme.primary))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.pick_zone(pick.clone(), cx))),
            );
        }
        let zone_name = if machine.timezone.is_empty() {
            "Not set".to_owned()
        } else {
            label(&machine.timezone)
        };
        let zone = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(icon("globe").size_4().text_color(theme.mist))
                    .child(div().font_weight(FontWeight::MEDIUM).child(zone_name))
                    .child(
                        div()
                            .text_color(theme.mist)
                            .child(now.strftime("UTC%:z").to_string()),
                    ),
            )
            .when(managed, |el| {
                el.child(div().w_full().max_w(px(360.)).child(self.zone_search.clone()))
                    .child(list)
            });

        div()
            .flex()
            .flex_col()
            .gap_8()
            .child(clock)
            .children(self.problem.clone().map(|p| problem(p, theme)))
            .when(!managed, |el| el.child(Self::unmanaged(theme)))
            .child(section("Time zone", None, zone))
            .child(section("Format", None, format))
            .into_any_element()
    }

    fn clock(now: &jiff::Zoned, theme: &Theme) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                display(56., 60.)
                    .font_features(tabular())
                    .child(now.strftime(format::time()).to_string()),
            )
            .child(
                div()
                    .text_color(theme.mist)
                    .child(now.strftime("%A, %B %-d, %Y").to_string()),
            )
    }

    fn keyboard(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(machine) = self.current() else {
            return self.loading(theme);
        };
        let mut select = Select::new(
            "keyboard",
            KEYBOARDS
                .iter()
                .map(|(code, name)| (SharedString::from(*code), SharedString::from(*name)))
                .collect(),
            if machine.keyboard.is_empty() {
                "us".to_owned()
            } else {
                machine.keyboard.clone()
            },
        );
        select.open = self.keyboard_open;
        select.width = 320.;
        select.disabled = !machine.managed || self.pending;
        let (toggle, pick) = (cx.entity().downgrade(), cx.entity().downgrade());
        let select = select.render(
            theme,
            move |open, _, cx| {
                let _ = toggle.update(cx, |this, cx| {
                    this.keyboard_open = open;
                    cx.notify();
                });
            },
            move |layout, _, cx| {
                let _ = pick.update(cx, |this, cx| this.pick_keyboard(layout.to_string(), cx));
            },
        );
        div()
            .flex()
            .flex_col()
            .gap_8()
            .children(self.problem.clone().map(|p| problem(p, theme)))
            .when(!machine.managed, |el| el.child(Self::unmanaged(theme)))
            .child(section("Layout", None, select))
            .children(self.shortcuts(theme, cx))
            .child(section(
                "Try it",
                None,
                div().w_full().max_w(px(360.)).child(self.trial.clone()),
            ))
            .into_any_element()
    }

    fn loading(&self, theme: &Theme) -> AnyElement {
        match &self.machine {
            Some(Err(error)) => problem(error_text(error), theme).into_any_element(),
            _ => pending(
                "computer-loading",
                "Looking up this computer's settings…",
                theme,
            ),
        }
    }
}

struct NewRecoveryKey {
    key: String,
    copied: bool,
}

impl NewRecoveryKey {
    fn show(key: String, cx: &mut App) {
        let view = cx.new(|_| Self { key, copied: false });
        dialog::show(view, cx);
    }
}

impl Render for NewRecoveryKey {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        dialog::card(576., &theme)
            .child(dialog::header(
                "New recovery key",
                "The old key no longer works. Write these 8 words down in order and keep them somewhere other than this computer.",
                &theme,
            ))
            .child(recovery_words(&self.key, &theme))
            .child(dialog::footer([
                button(
                    "copy-disk-recovery-key",
                    if self.copied { "Copied" } else { "Copy" },
                    Variant::Ghost,
                    Size::Default,
                    &theme,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(this.key.replace('-', " ")));
                    this.copied = true;
                    cx.notify();
                }))
                .into_any_element(),
                button("saved-disk-recovery-key", "I wrote it down", Variant::Primary, Size::Default, &theme)
                    .on_click(|_, _, cx| dialog::close(cx))
                    .into_any_element(),
            ]))
    }
}

/// How Super is written before a key, like ⌘ in ⌘C or Super+ in Super+C.
fn super_held() -> String {
    match crate::super_key() {
        "⌘" => "⌘".to_owned(),
        name => format!("{name}+"),
    }
}

impl Render for Computer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        match self.page {
            Page::About => self.about(&theme, cx),
            Page::Time => self.time(&theme, cx),
            Page::Keyboard => self.keyboard(&theme, cx),
        }
    }
}
