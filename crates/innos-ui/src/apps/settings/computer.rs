use std::{rc::Rc, time::Duration};

use api::{ApiError, DiskEncryption, Machine, MachineChange, System};
use gpui::{
    AnyElement, App, AppContext, ClipboardItem, Context, Entity, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window,
    div, prelude::FluentBuilder, px,
};

use serde::Deserialize;

use super::kit::{action, ask, badge, card, fact, hero, item, line, named, nothing, pills, quiet, tile, tiles};
use crate::{
    dialog,
    errors::error_text,
    format,
    parts::{display, pending, problem, section, tabular},
    select::Select,
    session::Session,
    theme::Theme,
    welcome::{KEYBOARDS, hostname, recovery_words},
    widgets::{Disable, Size, TextInput, Variant, button, icon, switch},
    zonemap::{self, MapView, ZoneMap},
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
    zone_map: Option<Rc<ZoneMap>>,
    zone_hover: Option<usize>,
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
        let live = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(5))
                    .await;
                let Ok(page) = this.update(cx, |this, cx| {
                    if this.page == Page::Time {
                        cx.notify()
                    }
                    this.page
                }) else {
                    break;
                };
                if page == Page::About
                    && let Ok(system) = live.system().await
                {
                    let _ = this.update(cx, |this, cx| {
                        this.system = Some(Ok(system));
                        cx.notify();
                    });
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
            zone_map: None,
            zone_hover: None,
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
        let clear = action("clipboard-clear", if self.cleared { "Cleared" } else { "Clear" }, theme).when(!self.cleared, |el| {
            el.on_click(cx.listener(|this, _, _, cx| {
                this.cleared = true;
                crate::compositor::send(serde_json::json!({ "type": "clipboard_clear" }), cx);
                cx.notify();
            }))
        });
        let this = cx.entity().downgrade();
        let primary = pills(
            "primary-key",
            keys.primary,
            &[(Primary::Super, crate::super_key()), (Primary::Ctrl, "Ctrl")],
            theme,
            move |primary, _, cx| {
                let value = if primary == Primary::Super { "super" } else { "ctrl" };
                let _ = this.update(cx, |this, cx| this.set_keys(serde_json::json!({ "primary": value }), cx));
            },
        );
        let mut rows = vec![
            item("Copy and paste with", None, primary, theme),
            item("Clipboard history", None, history, theme),
        ];
        if keys.clipboard_history {
            rows.push(
                line()
                    .child(named("Open it with", None, theme))
                    .child(
                        div()
                            .flex_none()
                            .px(px(8.))
                            .py(px(3.))
                            .rounded_md()
                            .bg(theme.foreground.alpha(0.05))
                            .text_size(px(13.))
                            .line_height(px(18.))
                            .child(crate::shortcut("Alt V")),
                    )
                    .child(clear)
                    .into_any_element(),
            );
        }
        Some(section("Clipboard", None, card(rows, theme)).into_any_element())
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
        let detail = if encryption.password {
            "On, unlocks with your sign-in password"
        } else {
            "On, unlocks itself on this computer"
        };
        let renew = encryption.replaceable.then(|| {
            action("new-recovery-key", if self.replacing { "Making a new key…" } else { "New recovery key" }, theme)
                .disabled(self.replacing)
                .on_click(cx.listener(|this, _, _, cx| this.ask_new_recovery_key(cx)))
        });
        let control = div().children(renew);
        Some(item("Disk encryption", Some(detail.into()), control, theme))
    }

    fn current(&self) -> Option<&Machine> {
        self.machine.as_ref().and_then(|m| m.as_ref().ok())
    }

    fn unmanaged(theme: &Theme) -> impl IntoElement {
        nothing("lock", "Install innaticalOS to change these", theme)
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
        let version = match system {
            Some(system) => format!("innaticalOS {}", system.version),
            None => "innaticalOS".to_owned(),
        };

        let typed = hostname(self.name.read(cx).value());
        let changed = machine.is_some_and(|m| m.hostname != typed);
        let rename = div()
            .flex()
            .items_center()
            .gap_2()
            .when(changed && managed, |el| {
                el.child(
                    button("rename", "Rename", Variant::Primary, Size::Default, theme)
                        .disabled(self.pending)
                        .on_click(cx.listener(|this, _, _, cx| this.rename(cx))),
                )
            })
            .child(div().w(px(240.)).child(self.name.clone()));

        let usage = system.map(|system| {
            let of = |used: u64, total: u64| {
                (
                    format!("{}%", format::percent(used, total).round()),
                    format!("{} of {}", format::bytes(used as f64), format::bytes(total as f64)),
                )
            };
            let memory = of(system.memory.used, system.memory.total);
            let cores = format!("{} cores, {}", system.cpu_cores, system.arch);
            let cpu = system.cpu_percent as f64;
            let mut all = vec![
                tile("about-cpu", "Processor", format!("{}%", cpu.round()), cores, Some(cpu), theme),
                tile(
                    "about-memory",
                    "Memory",
                    memory.0,
                    memory.1,
                    Some(format::percent(system.memory.used, system.memory.total)),
                    theme,
                ),
            ];
            if let Some(disk) = system.disk {
                let storage = of(disk.used, disk.total);
                let percent = format::percent(disk.used, disk.total);
                all.push(tile("about-storage", "Storage", storage.0, storage.1, Some(percent), theme));
            }
            tiles(all)
        });

        let mut rows = Vec::new();
        if machine.is_some() {
            rows.push(item("Name", None, rename, theme));
        }
        rows.extend(self.encryption(theme, cx));
        if let Some(system) = system {
            rows.extend(system.os.clone().map(|os| fact("System", os, theme)));
            rows.push(fact("Up for", format::uptime(system.uptime), theme));
        }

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
            .child(hero(badge("laptop", 64., theme), shown_name, version, theme))
            .children(trouble.map(|p| problem(p, theme)))
            .when(machine.is_some() && !managed, |el| {
                el.child(Self::unmanaged(theme))
            })
            .when(self.system.is_none(), |el| {
                el.child(pending("about-loading", "Looking up this computer…", theme))
            })
            .children(usage)
            .when(!rows.is_empty(), |el| el.child(card(rows, theme)))
            .into_any_element()
    }

    fn zone_picture(&self, zone: &str, matches: &[String], theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let map = self.zone_map.clone()?;
        let shown = self.zone_hover.and_then(|i| map.zones.get(i)).map_or(zone.to_owned(), |z| z.name.clone());
        let (city, region) = zonemap::city(&shown);
        let marks = matches.iter().filter_map(|m| map.find(m)).collect();
        let view = MapView { map, selected: zone.to_owned(), hover: self.zone_hover, marks };
        let (hover, pick) = (cx.entity().downgrade(), cx.entity().downgrade());
        let picture = zonemap::render(
            view,
            theme,
            move |zone, cx| {
                let _ = hover.update(cx, |this, cx| {
                    this.zone_hover = zone;
                    cx.notify();
                });
            },
            move |zone, cx| {
                let _ = pick.update(cx, |this, cx| {
                    if this.current().is_some_and(|m| m.managed) {
                        this.pick_zone(zone, cx);
                    }
                });
            },
        );
        let caption = div()
            .flex()
            .flex_wrap()
            .items_baseline()
            .gap_x_2()
            .child(div().font_weight(FontWeight::MEDIUM).child(city))
            .child(quiet(region, theme))
            .child(div().flex_1())
            .children(zonemap::clock(&shown).map(|time| quiet(time, theme).font_features(tabular())));
        Some(div().flex().flex_col().gap_3().p_4().child(picture).child(caption).into_any_element())
    }

    fn time(&mut self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if self.zone_map.is_none()
            && let Some(machine) = self.current()
        {
            self.zone_map = Some(Rc::new(ZoneMap::new(&machine.timezones)));
        }
        let clock24 = cx.global::<crate::prefs::Prefs>().look.clock24;
        let toggle = switch("clock24", clock24, false, theme)
            .on_click(|_, _, cx| crate::prefs::set_look(|look| look.clock24 = !look.clock24, cx));
        let format = item("24-hour time", None, toggle, theme);
        let Some(machine) = self.current() else {
            if self.machine.is_none() {
                return self.loading(theme);
            }
            return div()
                .flex()
                .flex_col()
                .gap_8()
                .child(Self::clock(&jiff::Zoned::now(), theme))
                .child(card(vec![format], theme))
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
        let picture = self.zone_picture(&machine.timezone, &matches, theme, cx);
        let hover = theme.hover;
        let mut list = div().flex().flex_col().gap_1().when(!matches.is_empty(), |el| el.px_1().pb_3());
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
        let mut rows: Vec<AnyElement> = picture.into_iter().collect();
        if managed {
            let find = line()
                .child(named("Time zone", None, theme))
                .child(div().w(px(260.)).child(self.zone_search.clone()));
            rows.push(div().child(find).child(list).into_any_element());
        }
        rows.push(format);

        div()
            .flex()
            .flex_col()
            .gap_8()
            .child(clock)
            .children(self.problem.clone().map(|p| problem(p, theme)))
            .when(!managed, |el| el.child(Self::unmanaged(theme)))
            .child(card(rows, theme))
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
        select.width = 280.;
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
            .child(card(
                vec![
                    item("Layout", None, select, theme),
                    item("Try it", None, div().w(px(280.)).child(self.trial.clone()), theme),
                ],
                theme,
            ))
            .children(self.shortcuts(theme, cx))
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
