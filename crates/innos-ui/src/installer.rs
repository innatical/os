use std::{cell::Cell, collections::HashMap, rc::Rc, time::Duration};

use gpui::{
    AnyElement, App, AppContext, Bounds, Context, Entity, Focusable, FontWeight, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, ParentElement, Pixels, Render, SharedString,
    StatefulInteractiveElement, Styled, Task, Window, canvas, div, prelude::FluentBuilder, px,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    color::Color,
    confirm::TypedName,
    format::bytes,
    parts::problem,
    theme::Theme,
    welcome::{card, field, keyboard_picker, page_with, recovery_words, steps, text_button, wrote_down},
    widgets::{Disable, Size, TextInput, Variant, button, checkbox, icon},
};

const GIB: u64 = 1024 * 1024 * 1024;
const ESP: u64 = 512 * 1024 * 1024;

#[derive(Deserialize, Clone, Default)]
#[serde(default)]
struct Partition {
    path: String,
    start: u64,
    size: u64,
    fstype: Option<String>,
    label: Option<String>,
    esp: bool,
    system: Option<String>,
    shrink_to: Option<u64>,
    blocked: Option<String>,
    setup: bool,
}

impl Partition {
    fn name(&self) -> String {
        self.system
            .clone()
            .or_else(|| self.label.clone())
            .unwrap_or_else(|| self.path.trim_start_matches("/dev/").to_owned())
    }
}

#[derive(Deserialize, Clone, Default)]
#[serde(default)]
struct Gap {
    start: u64,
    size: u64,
}

#[derive(Deserialize, Clone, Default)]
#[serde(default)]
struct Disk {
    path: String,
    model: Option<String>,
    size: u64,
    table: Option<String>,
    medium: bool,
    keep: bool,
    mac: bool,
    systems: Vec<String>,
    partitions: Vec<Partition>,
    free: Vec<Gap>,
}

impl Disk {
    fn name(&self) -> String {
        self.model.clone().unwrap_or_else(|| self.path.trim_start_matches("/dev/").to_owned())
    }
}

#[derive(Deserialize, Clone, Default, PartialEq)]
#[serde(default)]
struct Install {
    disk: String,
    model: Option<String>,
    partition: String,
    encrypted: bool,
}

impl Install {
    fn name(&self) -> String {
        self.model.clone().filter(|m| !m.is_empty()).unwrap_or_else(|| self.disk.trim_start_matches("/dev/").to_owned())
    }
}

#[derive(Deserialize, Clone, Default)]
#[serde(default)]
struct Found {
    locked: bool,
    versions: Vec<String>,
    usb: String,
    newer: bool,
    older: bool,
    password: bool,
    keyboard: Option<String>,
}

#[derive(Deserialize, Clone, Default)]
struct Probe {
    efi: bool,
    #[serde(default)]
    tpm: bool,
    #[serde(default)]
    secure_boot: bool,
    #[serde(default)]
    unlocks_itself: bool,
    #[serde(default)]
    min: u64,
    #[serde(default)]
    setup: Option<String>,
    disks: Vec<Disk>,
    #[serde(default)]
    installs: Vec<Install>,
}

#[derive(Deserialize, Clone, Default)]
#[serde(default)]
struct Status {
    state: String,
    kind: String,
    step: Option<String>,
    progress: f64,
    error: Option<String>,
    recovery_key: Option<String>,
    setup: bool,
    mok: bool,
}

#[derive(Serialize, Clone, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum How {
    Erase,
    Free { start: u64 },
    Shrink {
        partition: String,
        size: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        passphrase: Option<String>,
    },
}

#[derive(Clone, PartialEq)]
struct Choice {
    id: String,
    how: How,
    title: String,
    detail: String,
    erases: bool,
    range: Option<(u64, u64)>,
}

#[derive(Default)]
struct Options {
    found: Vec<Choice>,
    blocked: Vec<String>,
    locked: Vec<(String, String)>,
}

fn options(disk: &Disk, min: u64, unlocked: &HashMap<String, Option<u64>>) -> Options {
    let has_esp = disk.partitions.iter().any(|p| p.esp && p.fstype.as_deref() == Some("vfat"));
    let need = min + GIB + if has_esp { 0 } else { ESP };
    let mut found = Vec::new();
    let mut blocked = Vec::new();
    let mut locked = Vec::new();
    let others = disk.systems.join(" and ");
    if disk.size >= min + GIB + ESP && !disk.keep {
        found.push(Choice {
            id: "erase".into(),
            how: How::Erase,
            title: "Erase this disk and install".into(),
            detail: if others.is_empty() {
                "Everything on this disk will be deleted.".into()
            } else {
                format!("{others} and everything else on this disk will be deleted.")
            },
            erases: true,
            range: None,
        });
    }
    if disk.table.as_deref() == Some("gpt") {
        for gap in disk.free.iter().filter(|g| g.size >= need) {
            found.push(Choice {
                id: format!("free-{}", gap.start),
                how: How::Free { start: gap.start },
                title: format!("Use the {} of free space", bytes(gap.size as f64)),
                detail: if others.is_empty() {
                    "Nothing on the disk is touched.".into()
                } else {
                    format!("{others} stays as it is. You'll pick which to start each time.")
                },
                erases: false,
                range: None,
            });
        }
        for part in &disk.partitions {
            let name = part.name();
            match part.blocked.as_deref() {
                Some("bitlocker") => {
                    blocked.push(format!(
                        "{} uses BitLocker, so its space can't be resized from here. Shrink it in Windows' Disk Management, then use the free space.",
                        part.system.as_deref().unwrap_or("Windows")
                    ));
                    continue;
                }
                Some("hibernated") => {
                    blocked.push(format!(
                        "{name} didn't fully shut down, so its space can't be resized. Start it, hold Shift while you choose Shut down, then start from the USB again."
                    ));
                    continue;
                }
                _ => {}
            }
            let encrypted = part.blocked.as_deref() == Some("encrypted");
            let shrink_to = match unlocked.get(&part.path) {
                Some(measured) if encrypted => *measured,
                None if encrypted => {
                    locked.push((part.path.clone(), name));
                    continue;
                }
                _ => part.shrink_to,
            };
            let Some(shrink_to) = shrink_to else {
                if encrypted {
                    blocked.push(format!(
                        "{name} doesn't have enough free space to make room. innaticalOS needs {}.",
                        bytes(need as f64)
                    ));
                }
                continue;
            };
            let most = part.size.saturating_sub(shrink_to);
            if most < need {
                blocked.push(format!(
                    "{name} doesn't have enough free space to make room. innaticalOS needs {}.",
                    bytes(need as f64)
                ));
                continue;
            }
            found.push(Choice {
                id: format!("shrink-{}", part.path),
                how: How::Shrink { partition: part.path.clone(), size: part.size - need, passphrase: None },
                title: format!("Install next to {name}"),
                detail: if encrypted {
                    format!("Makes room by shrinking {name}. Its files stay, and it stays encrypted.")
                } else {
                    format!("Makes room by shrinking {name}. Its files stay.")
                },
                erases: false,
                range: Some((need, most)),
            });
        }
    } else if !disk.systems.is_empty() {
        blocked.push(format!("This disk uses an older layout (MBR), so installing next to {others} isn't possible."));
    }
    Options { found, blocked, locked }
}

fn prepared(probe: &Probe) -> Option<Plan> {
    probe.setup.as_ref()?;
    let disk = probe.disks.iter().find(|d| d.partitions.iter().any(|p| p.setup))?;
    let ours = disk.partitions.iter().find(|p| p.setup)?;
    let gap = disk.free.iter().find(|g| ours.start.abs_diff(g.start + g.size) <= 1 << 20)?;
    let how = How::Free { start: gap.start };
    let choice = options(disk, probe.min, &HashMap::new()).found.into_iter().find(|c| c.how == how)?;
    Some(Plan { disk: disk.clone(), choice, how, size: gap.size })
}

#[derive(Clone)]
struct Plan {
    disk: Disk,
    choice: Choice,
    how: How,
    size: u64,
}

#[derive(Clone)]
enum Step {
    Welcome,
    Disk,
    How(Disk),
    Password(Plan),
    Confirm(Plan),
    Installing,
    Recovery,
    Done,
    Repair,
    RepairOf(Install),
}

pub struct Installer {
    step: Step,
    probe: Option<Probe>,
    status: Option<Status>,
    problem: Option<SharedString>,
    picked: Option<String>,
    size: Option<u64>,
    saved: bool,
    track: Rc<Cell<Bounds<Pixels>>>,
    dragging: bool,
    passphrase: Entity<TextInput>,
    password: Entity<TextInput>,
    again: Entity<TextInput>,
    keyboard: String,
    keyboard_open: bool,
    focus_password: bool,
    unlocking: bool,
    unlock_problem: Option<SharedString>,
    unlocked: HashMap<String, Option<u64>>,
    secrets: HashMap<String, String>,
    setup: bool,
    arriving: bool,
    focus_passphrase: bool,
    found: Option<Found>,
    repair_key: Option<String>,
    reset: bool,
    erasing: Option<TypedName>,
    _poll: Option<Task<()>>,
}

impl Installer {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let status = Self::ask(json!({ "type": "status" }), cx);
        cx.spawn(async move |this, cx| {
            let Ok(now) = status.await else { return };
            let now: Status = serde_json::from_value(now).unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                this.setup = now.setup;
                match now.state.as_str() {
                    "running" => this.go(Step::Installing, cx),
                    "done" if now.recovery_key.is_some() => this.go(Step::Recovery, cx),
                    "done" => this.go(Step::Done, cx),
                    _ if now.setup => {
                        this.arriving = true;
                        this.scan(cx);
                        this.go(Step::Disk, cx);
                    }
                    _ => {}
                }
                this.status = Some(now);
                cx.notify();
            });
        })
        .detach();
        let passphrase = cx.new(|cx| TextInput::new(cx).secret().placeholder("Passphrase or recovery key"));
        let this = cx.entity().downgrade();
        passphrase.update(cx, |input, _| {
            input.on_submit(move |_, cx| {
                let _ = this.update(cx, |this, cx| this.unlock(cx));
            });
        });
        let password = cx.new(|cx| TextInput::new(cx).secret());
        let again = cx.new(|cx| TextInput::new(cx).secret());
        for (input, next) in [(&password, &again), (&again, &password)] {
            cx.observe(input, |_, _, cx| cx.notify()).detach();
            let (this, next) = (cx.entity().downgrade(), next.downgrade());
            input.update(cx, |input, _| {
                input.on_submit(move |_, cx| {
                    let _ = this.update(cx, |this, cx| this.choose_password(cx));
                });
                input.on_tab(move |_, window, cx| {
                    if let Some(next) = next.upgrade() {
                        let focus = next.read(cx).focus_handle(cx);
                        window.focus(&focus, cx);
                    }
                });
            });
        }
        Self {
            step: Step::Welcome,
            probe: None,
            status: None,
            problem: None,
            picked: None,
            size: None,
            saved: false,
            track: Rc::default(),
            dragging: false,
            passphrase,
            password,
            again,
            keyboard: "us".into(),
            keyboard_open: false,
            focus_password: false,
            unlocking: false,
            unlock_problem: None,
            unlocked: HashMap::new(),
            secrets: HashMap::new(),
            setup: false,
            arriving: false,
            focus_passphrase: false,
            found: None,
            repair_key: None,
            reset: false,
            erasing: None,
            _poll: None,
        }
    }

    fn ask(request: Value, cx: &App) -> impl std::future::Future<Output = Result<Value, String>> + use<> {
        crate::compositor::request(json!({ "type": "installer", "request": request }), cx)
    }

    fn go(&mut self, step: Step, cx: &mut Context<Self>) {
        if let Step::How(disk) = &step {
            let Options { found, locked, .. } = options(disk, self.probe.as_ref().map_or(0, |p| p.min), &self.unlocked);
            self.picked = match (found.len(), locked.first()) {
                (1, None) => Some(found[0].id.clone()),
                (0, Some((path, _))) => Some(format!("unlock-{path}")),
                _ => None,
            };
            self.focus_passphrase = self.picked.as_ref().is_some_and(|p| p.starts_with("unlock-"));
            self.unlock_problem = None;
            self.size = None;
        }
        self.erasing = match &step {
            Step::Confirm(plan) if plan.choice.erases && !plan.disk.partitions.is_empty() => {
                Some(TypedName::new(plan.disk.name(), cx))
            }
            _ => None,
        };
        self.focus_password = matches!(step, Step::Password(_));
        self.keyboard_open = false;
        self._poll = matches!(step, Step::Installing).then(|| self.poll(cx));
        self.step = step;
        cx.notify();
    }

    fn poll(&mut self, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(700)).await;
                let Ok(status) = this.update(cx, |_, cx| Self::ask(json!({ "type": "status" }), cx)) else { break };
                let Ok(now) = status.await else { continue };
                let now: Status = serde_json::from_value(now).unwrap_or_default();
                let finished = this.update(cx, |this, cx| {
                    let state = now.state.clone();
                    let key = now.recovery_key.is_some();
                    let error = now.error.clone();
                    this.status = Some(now);
                    match state.as_str() {
                        "done" => this.go(if key { Step::Recovery } else { Step::Done }, cx),
                        "failed" => {
                            let repairing = this.repairing();
                            this.problem = Some(error.unwrap_or_else(|| "It didn't finish.".into()).into());
                            if repairing {
                                this.scan(cx);
                                this.go(Step::Repair, cx);
                            } else {
                                this.go(Step::Disk, cx);
                            }
                        }
                        _ => {
                            cx.notify();
                            return false;
                        }
                    }
                    true
                });
                if !matches!(finished, Ok(false)) {
                    break;
                }
            }
        })
    }

    fn repairing(&self) -> bool {
        self.status.as_ref().is_some_and(|s| matches!(s.kind.as_str(), "repair" | "update"))
    }

    fn kind(&self) -> &str {
        match self.status.as_ref().map(|s| s.kind.as_str()) {
            Some("repair" | "update") if self.found.as_ref().is_some_and(|f| f.newer) => "update",
            Some(kind) => kind,
            None => "install",
        }
    }

    fn unlocks_itself(&self) -> bool {
        self.probe.as_ref().is_none_or(|p| p.unlocks_itself)
    }

    fn review(&mut self, plan: Plan, cx: &mut Context<Self>) {
        let step = if self.unlocks_itself() { Step::Confirm(plan) } else { Step::Password(plan) };
        self.go(step, cx);
    }

    fn password_ready(&self, cx: &App) -> bool {
        let password = self.password.read(cx).value();
        password.chars().count() >= 12 && self.again.read(cx).value() == password
    }

    fn choose_password(&mut self, cx: &mut Context<Self>) {
        if let Step::Password(plan) = &self.step
            && self.password_ready(cx)
        {
            self.go(Step::Confirm(plan.clone()), cx);
        }
    }

    fn pick_keyboard(&mut self, layout: String, cx: &mut Context<Self>) {
        crate::compositor::send(json!({ "type": "keyboard_layout", "layout": layout }), cx);
        self.keyboard = layout;
        self.keyboard_open = false;
        cx.notify();
    }

    fn forget_secrets(&mut self, cx: &mut Context<Self>) {
        self.unlocked.clear();
        self.secrets.clear();
        self.repair_key = None;
        for input in [&self.passphrase, &self.password, &self.again] {
            input.update(cx, |input, cx| input.clear(cx));
        }
    }

    fn unlock(&mut self, cx: &mut Context<Self>) {
        if let Step::RepairOf(install) = &self.step {
            let key = self.passphrase.read(cx).value().to_owned();
            if !key.is_empty() {
                self.inspect(install.clone(), Some(key), cx);
            }
            return;
        }
        let Some(partition) = self.picked.as_ref().and_then(|p| p.strip_prefix("unlock-")).map(str::to_owned) else { return };
        let passphrase = self.passphrase.read(cx).value().to_owned();
        if self.unlocking || passphrase.is_empty() {
            return;
        }
        self.unlocking = true;
        self.unlock_problem = None;
        let call = Self::ask(json!({ "type": "unlock", "partition": partition, "passphrase": passphrase }), cx);
        cx.spawn(async move |this, cx| {
            let result = call.await;
            let _ = this.update(cx, |this, cx| {
                this.unlocking = false;
                match result {
                    Ok(measured) => {
                        let shrink_to = measured["shrink_to"].as_u64();
                        this.unlocked.insert(partition.clone(), shrink_to);
                        this.secrets.insert(partition.clone(), passphrase);
                        this.passphrase.update(cx, |input, cx| input.clear(cx));
                        this.picked = shrink_to.map(|_| format!("shrink-{partition}"));
                        this.size = None;
                    }
                    Err(error) => {
                        this.unlock_problem = Some(error.into());
                        this.passphrase.update(cx, |input, cx| input.clear(cx));
                        this.focus_passphrase = true;
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn scan(&mut self, cx: &mut Context<Self>) {
        self.probe = None;
        self.problem = None;
        self.forget_secrets(cx);
        let probe = Self::ask(json!({ "type": "probe" }), cx);
        cx.spawn(async move |this, cx| {
            let result = probe.await;
            let _ = this.update(cx, |this, cx| {
                let decoded = result.and_then(|v| {
                    serde_json::from_value::<Probe>(v.clone()).map_err(|e| {
                        let mut seen = v.to_string();
                        seen.truncate(240);
                        format!("The installer's answer didn't make sense ({e}): {seen}")
                    })
                });
                match decoded {
                    Ok(probe) => {
                        let ready = std::mem::take(&mut this.arriving).then(|| prepared(&probe)).flatten();
                        this.probe = Some(probe);
                        if let (Some(plan), Step::Disk) = (ready, &this.step) {
                            this.go(Step::How(plan.disk.clone()), cx);
                            this.picked = Some(plan.choice.id.clone());
                            this.review(plan, cx);
                        }
                    }
                    Err(error) => this.problem = Some(error.into()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn start(&mut self, disk: String, how: How, cx: &mut Context<Self>) {
        self.problem = None;
        let mut request = json!({ "type": "install", "disk": disk, "how": how, "keyboard": self.keyboard });
        if !self.unlocks_itself() {
            request["password"] = json!(self.password.read(cx).value());
        }
        let install = Self::ask(request, cx);
        cx.spawn(async move |this, cx| {
            let result = install.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(_) => {
                    this.forget_secrets(cx);
                    this.go(Step::Installing, cx);
                }
                Err(error) => {
                    this.problem = Some(error.into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn inspect(&mut self, install: Install, recovery_key: Option<String>, cx: &mut Context<Self>) {
        if self.unlocking {
            return;
        }
        self.unlocking = true;
        self.unlock_problem = None;
        let mut request = json!({ "type": "inspect", "partition": install.partition });
        if let Some(key) = &recovery_key {
            request["recovery_key"] = json!(key);
        }
        let call = Self::ask(request, cx);
        cx.spawn(async move |this, cx| {
            let result = call.await;
            let _ = this.update(cx, |this, cx| {
                this.unlocking = false;
                this.passphrase.update(cx, |input, cx| input.clear(cx));
                match result.and_then(|v| serde_json::from_value::<Found>(v).map_err(|e| e.to_string())) {
                    Ok(found) => {
                        this.focus_passphrase = found.locked;
                        if let Some(layout) = found.keyboard.clone().filter(|_| found.locked) {
                            this.pick_keyboard(layout, cx);
                        }
                        if !found.locked {
                            this.repair_key = recovery_key;
                        }
                        this.found = Some(found);
                    }
                    Err(error) => {
                        this.unlock_problem = Some(error.into());
                        this.focus_passphrase = recovery_key.is_some();
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn repair(&mut self, install: &Install, cx: &mut Context<Self>) {
        self.problem = None;
        let mut request = json!({ "type": "repair", "partition": install.partition, "reset": self.reset });
        if let Some(key) = &self.repair_key {
            request["recovery_key"] = json!(key);
        }
        let call = Self::ask(request, cx);
        cx.spawn(async move |this, cx| {
            let result = call.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(_) => {
                    this.forget_secrets(cx);
                    this.status = Some(Status { state: "running".into(), kind: "repair".into(), ..Status::default() });
                    this.go(Step::Installing, cx);
                }
                Err(error) => {
                    this.problem = Some(error.into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn repair_list_card(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut body = div().flex().flex_col().gap_4();
        if let Some(text) = self.problem.clone() {
            body = body.child(problem(text, theme)).child(
                button("repair-retry", "Look again", Variant::Secondary, Size::Default, theme)
                    .on_click(cx.listener(|this, _, _, cx| this.scan(cx))),
            );
        }
        let mut intro = None;
        match &self.probe {
            None => intro = Some("Looking for innaticalOS on this computer…".into()),
            Some(probe) if probe.installs.is_empty() => {
                body = body.child(div().text_color(theme.mist).child("innaticalOS isn't installed on any disk in this computer."));
            }
            Some(probe) => {
                intro = Some("Your files, apps and accounts stay as they are.".into());
                for (index, install) in probe.installs.iter().enumerate() {
                    let picked = install.clone();
                    let detail = if install.encrypted { "Encrypted" } else { "Not encrypted" };
                    body = body.child(
                        choice(SharedString::from(format!("repair-{index}")), false, false, theme)
                            .child(icon("hard-drive").size(px(24.)).text_color(theme.mist))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().truncate().font_weight(FontWeight::MEDIUM).child(install.name()))
                                    .child(div().text_size(px(14.)).text_color(theme.mist).child(detail)),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.found = None;
                                this.reset = false;
                                this.problem = None;
                                this.go(Step::RepairOf(picked.clone()), cx);
                                this.inspect(picked.clone(), None, cx);
                            })),
                    );
                }
            }
        }
        card("Repair or update", intro, self.top(Some(Step::Welcome), theme, cx), body.into_any_element(), theme)
    }

    fn repair_card(&self, install: &Install, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let top = self.top(Some(Step::Repair), theme, cx);
        let mut body = div().flex().flex_col().gap_6();
        let Some(found) = self.found.clone() else {
            let intro = self.unlock_problem.is_none().then(|| "Unlocking the disk…".into());
            let body = body.children(self.unlock_problem.clone().map(|p| problem(p, theme)));
            return card(install.name(), intro, top, body.into_any_element(), theme);
        };
        if found.locked {
            let target = install.clone();
            body = body
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(div().flex_1().min_w_0().child(self.passphrase.clone()))
                        .child(
                            button("repair-unlock", if self.unlocking { "Unlocking…" } else { "Unlock" }, Variant::Primary, Size::Default, theme)
                                .disabled(self.unlocking)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let key = this.passphrase.read(cx).value().to_owned();
                                    if !key.is_empty() {
                                        this.inspect(target.clone(), Some(key), cx);
                                    }
                                })),
                        ),
                )
                .children(self.unlock_problem.clone().map(|p| problem(p, theme)));
            return card(
                install.name(),
                Some(if found.password {
                    "This disk is encrypted. Enter your password, or the recovery key you saved when you installed innaticalOS.".into()
                } else {
                    "This disk is encrypted. Enter the recovery key you saved when you installed innaticalOS.".into()
                }),
                top,
                body.into_any_element(),
                theme,
            );
        }
        let line = |glyph: &'static str, text: String| {
            div()
                .flex()
                .gap_3()
                .text_size(px(14.))
                .child(icon(glyph).size(px(14.)).mt(px(2.)).flex_none().text_color(theme.mist))
                .child(div().flex_1().min_w_0().child(text))
        };
        let installed = found.versions.first().cloned().unwrap_or_else(|| "none".into());
        let mut lines = div().flex().flex_col().gap_3().child(line("hard-drive", format!("Installed version: {installed}. This USB: {}.", found.usb)));
        if found.older {
            body = body.child(lines).child(problem(
                "This USB has an older version than the one installed. Make a USB with the latest version to repair this computer.",
                theme,
            ));
            return card(install.name(), None, top, body.into_any_element(), theme);
        }
        lines = lines.child(line(
            "wrench",
            if found.newer {
                "Installs the new version next to the current one and repairs the boot loader. You can still start the current version by holding Space as the computer starts.".into()
            } else {
                "Copies innaticalOS from this USB again and repairs the boot loader.".into()
            },
        ));
        lines = lines.child(line("folder", "Your files, apps, accounts and Wi-Fi networks stay.".into()));
        let reset = div()
            .id("repair-reset")
            .flex()
            .gap_3()
            .cursor_pointer()
            .child(checkbox("repair-reset-box", self.reset, theme.primary, theme))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().text_size(px(14.)).font_weight(FontWeight::MEDIUM).child("Also reset system settings"))
                    .child(div().text_size(px(14.)).text_color(theme.mist).child(
                        "Use this if the system still breaks after a repair. Settings outside your home folder go back to how they were after installing. A snapshot of the old ones is kept.",
                    )),
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.reset = !this.reset;
                cx.notify();
            }));
        let target = install.clone();
        let label = if found.newer { format!("Update to {}", found.usb) } else { "Repair".into() };
        body = body
            .child(lines)
            .child(reset)
            .children(self.problem.clone().map(|p| problem(p, theme)))
            .child(
                button("repair-start", label, Variant::Primary, Size::Large, theme)
                    .w_full()
                    .on_click(cx.listener(move |this, _, _, cx| this.repair(&target, cx))),
            );
        card(install.name(), None, top, body.into_any_element(), theme)
    }

    fn send(&mut self, request: Value, cx: &mut Context<Self>) {
        let call = Self::ask(request, cx);
        cx.spawn(async move |this, cx| {
            if let Err(error) = call.await {
                let _ = this.update(cx, |this, cx| {
                    this.problem = Some(error.into());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn stepper(&self, theme: &Theme) -> Option<AnyElement> {
        if self.repairing() || matches!(self.step, Step::Repair | Step::RepairOf(_)) {
            return None;
        }
        let asks = self.probe.as_ref().is_some_and(|p| !p.unlocks_itself);
        let names: &[&'static str] =
            if asks { &["Disk", "Password", "Review", "Install", "Recovery key"] } else { &["Disk", "Review", "Install", "Recovery key"] };
        let shift = usize::from(asks);
        let current = match self.step {
            Step::Welcome => return None,
            Step::Disk | Step::How(_) => 0,
            Step::Password(_) => 1,
            Step::Confirm(_) => 1 + shift,
            Step::Installing => 2 + shift,
            Step::Recovery => 3 + shift,
            Step::Done => names.len(),
            Step::Repair | Step::RepairOf(_) => return None,
        };
        Some(steps(names, current, theme))
    }

    fn top(&self, back: Option<Step>, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut top = Vec::new();
        if let Some(back) = back {
            top.push(
                div()
                    .id("installer-back")
                    .flex()
                    .items_center()
                    .gap_2()
                    .mb(px(-8.))
                    .text_size(px(14.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.mist)
                    .cursor_pointer()
                    .child(icon("arrow-left").size(px(13.)).text_color(theme.mist))
                    .child("Back")
                    .on_click(cx.listener(move |this, _, _, cx| this.go(back.clone(), cx)))
                    .into_any_element(),
            );
        }
        top.extend(self.stepper(theme));
        top
    }

    fn disk_card(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let top = self.top(Some(Step::Welcome), theme, cx);
        if self.probe.as_ref().is_some_and(|p| !p.efi) {
            return card(
                "Start from the USB in UEFI mode",
                Some("This PC started the USB in its old legacy mode. Restart, open the boot menu (often F12, F11 or Esc at power-on) and pick the USB entry that starts with \"UEFI:\". If there isn't one, turn off CSM or Legacy boot in the BIOS settings.".into()),
                top,
                div().into_any_element(),
                theme,
            );
        }
        let mut body = div().flex().flex_col().gap_4();
        if let Some(text) = self.problem.clone() {
            body = body.child(problem(text, theme)).child(
                button("installer-retry", "Look again", Variant::Secondary, Size::Default, theme)
                    .on_click(cx.listener(|this, _, _, cx| this.scan(cx))),
            );
        }
        if let Some(probe) = &self.probe {
            let disks: Vec<&Disk> = probe.disks.iter().filter(|d| !d.medium).collect();
            if disks.is_empty() {
                body = body.child(div().text_color(theme.mist).child(if self.setup { "No disks found." } else { "No disks found besides the USB." }));
            }
            for (index, disk) in disks.into_iter().enumerate() {
                let found = options(disk, probe.min, &self.unlocked);
                let fits = !found.found.is_empty() || !found.locked.is_empty();
                let mut detail = bytes(disk.size as f64);
                if !disk.systems.is_empty() {
                    detail.push_str(&format!(" · {}", disk.systems.join(", ")));
                } else if disk.partitions.is_empty() {
                    detail.push_str(" · Empty");
                }
                if !fits {
                    detail.push_str(" · Not enough room");
                }
                let picked = disk.clone();
                body = body.child(
                    choice(SharedString::from(format!("disk-{index}")), false, !fits, theme)
                        .child(icon("hard-drive").size(px(24.)).text_color(theme.mist))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .child(div().truncate().font_weight(FontWeight::MEDIUM).child(disk.name()))
                                .child(div().text_size(px(14.)).text_color(theme.mist).child(detail)),
                        )
                        .when(fits, |el| el.on_click(cx.listener(move |this, _, _, cx| this.go(Step::How(picked.clone()), cx)))),
                );
            }
        }
        let intro = self.probe.is_none().then(|| "Looking at this computer's disks…".into());
        card("Where should it go?", intro, top, body.into_any_element(), theme)
    }

    fn chosen_size(&self, range: (u64, u64)) -> u64 {
        self.size.unwrap_or_else(|| ((range.0 + range.1) as f64 / 2. / GIB as f64).round() as u64 * GIB)
    }

    fn set_size(&mut self, x: Pixels, range: (u64, u64), cx: &mut Context<Self>) {
        let bounds = self.track.get();
        if bounds.size.width <= px(0.) {
            return;
        }
        let fraction = ((x - bounds.origin.x) / bounds.size.width).clamp(0., 1.) as f64;
        let (low, high) = (range.0.div_ceil(GIB), range.1 / GIB);
        let gib = low as f64 + (high.saturating_sub(low)) as f64 * fraction;
        self.size = Some(gib.round() as u64 * GIB);
        cx.notify();
    }

    fn slider(&self, range: (u64, u64), theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let (low, high) = (range.0.div_ceil(GIB), range.1 / GIB);
        let value = self.chosen_size(range) / GIB;
        let fraction = if high > low { (value.saturating_sub(low)) as f32 / (high - low) as f32 } else { 1. };
        let track = self.track.clone();
        div()
            .id("installer-size")
            .relative()
            .h(px(20.))
            .w_full()
            .cursor_pointer()
            .child(
                canvas(move |bounds, _, _| track.set(bounds), |_, _, _, _| {})
                    .absolute()
                    .inset_0(),
            )
            .child(div().absolute().left_0().right_0().top(px(8.)).h(px(4.)).rounded_full().bg(theme.raised))
            .child(div().absolute().left_0().top(px(8.)).h(px(4.)).w(gpui::relative(fraction)).rounded_full().bg(theme.primary))
            .child(
                div()
                    .absolute()
                    .top(px(2.))
                    .left(gpui::relative(fraction))
                    .ml(px(-8.))
                    .size(px(16.))
                    .rounded_full()
                    .border_2()
                    .border_color(theme.primary)
                    .bg(Color::WHITE),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.dragging = true;
                    this.set_size(event.position.x, range, cx);
                }),
            )
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                if this.dragging && event.pressed_button == Some(MouseButton::Left) {
                    this.set_size(event.position.x, range, cx);
                } else {
                    this.dragging = false;
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.dragging = false))
            .into_any_element()
    }

    fn how_card(&self, disk: &Disk, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let min = self.probe.as_ref().map_or(0, |p| p.min);
        let Options { found, blocked, locked } = options(disk, min, &self.unlocked);
        let picked = found.iter().find(|c| Some(&c.id) == self.picked.as_ref()).cloned();
        let mut list = div().flex().flex_col().gap_3();
        for item in &found {
            let id = item.id.clone();
            list = list.child(
                choice(SharedString::from(format!("how-{}", item.id)), picked.as_ref().is_some_and(|p| p.id == item.id), false, theme)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(div().font_weight(FontWeight::MEDIUM).child(item.title.clone()))
                            .child(div().text_size(px(14.)).text_color(theme.mist).child(item.detail.clone())),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.picked = Some(id.clone());
                        cx.notify();
                    })),
            );
        }
        for (path, name) in locked {
            let id = format!("unlock-{path}");
            let open = self.picked.as_deref() == Some(id.as_str());
            let mut inner = div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().font_weight(FontWeight::MEDIUM).child(format!("Install next to {name}")))
                        .child(
                            div()
                                .text_size(px(14.))
                                .text_color(theme.mist)
                                .child(format!("{name} is encrypted. Unlock it with its passphrase or recovery key to make room.")),
                        ),
                );
            if open {
                inner = inner
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(div().flex_1().min_w_0().child(self.passphrase.clone()))
                            .child(
                                button(
                                    "installer-unlock",
                                    if self.unlocking { "Unlocking…" } else { "Unlock" },
                                    Variant::Primary,
                                    Size::Default,
                                    theme,
                                )
                                .disabled(self.unlocking)
                                .on_click(cx.listener(|this, _, _, cx| this.unlock(cx))),
                            ),
                    )
                    .children(self.unlock_problem.clone().map(|p| problem(p, theme)));
            }
            list = list.child(
                choice(SharedString::from(format!("how-{id}")), open, false, theme).child(inner).on_click(cx.listener(
                    move |this, _, _, cx| {
                        if this.picked.as_ref() != Some(&id) {
                            this.picked = Some(id.clone());
                            this.unlock_problem = None;
                            this.focus_passphrase = true;
                            cx.notify();
                        }
                    },
                )),
            );
        }
        let mut body = div().flex().flex_col().gap_6().child(list);
        if let Some(range) = picked.as_ref().and_then(|p| p.range) {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(format!("Space for innaticalOS: {}", bytes(self.chosen_size(range) as f64))),
                    )
                    .child(self.slider(range, theme, cx)),
            );
        }
        for text in blocked {
            body = body.child(div().text_size(px(14.)).text_color(theme.mist).child(text));
        }
        let target = disk.clone();
        body = body.child(
            button("installer-how", "Continue", Variant::Primary, Size::Large, theme)
                .w_full()
                .disabled(picked.is_none())
                .on_click(cx.listener(move |this, _, _, cx| {
                    let Some(choice) = picked.clone() else { return };
                    let (how, size) = match (&choice.how, choice.range) {
                        (How::Shrink { partition, .. }, Some(range)) => {
                            let chosen = this.chosen_size(range);
                            let total = target.partitions.iter().find(|p| &p.path == partition).map_or(0, |p| p.size);
                            let how = How::Shrink {
                                partition: partition.clone(),
                                size: total.saturating_sub(chosen),
                                passphrase: this.secrets.get(partition).cloned(),
                            };
                            (how, chosen)
                        }
                        (How::Free { start }, _) => {
                            (choice.how.clone(), target.free.iter().find(|g| g.start == *start).map_or(target.size, |g| g.size))
                        }
                        _ => (choice.how.clone(), target.size),
                    };
                    this.review(Plan { disk: target.clone(), choice, how, size }, cx);
                })),
        );
        let mut intro = bytes(disk.size as f64);
        if !disk.systems.is_empty() {
            intro.push_str(&format!(" · {}", disk.systems.join(", ")));
        }
        card(disk.name(), Some(intro.into()), self.top(Some(Step::Disk), theme, cx), body.into_any_element(), theme)
    }

    fn password_card(&self, plan: &Plan, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let ready = self.password_ready(cx);
        let again = self.again.read(cx).value();
        let mismatch = !again.is_empty() && again != self.password.read(cx).value();
        let body = div()
            .flex()
            .flex_col()
            .gap_5()
            .child(field("Password", self.password.clone(), Some(("At least 12 characters.", theme.mist))))
            .child(field("Password again", self.again.clone(), mismatch.then_some(("The passwords don't match.", theme.destructive))))
            .child(
                button("installer-password", "Continue", Variant::Primary, Size::Large, theme)
                    .w_full()
                    .disabled(!ready)
                    .on_click(cx.listener(|this, _, _, cx| this.choose_password(cx))),
            );
        card(
            "Choose your password",
            Some("You'll type it when this computer starts. It unlocks the disk and signs you in, and your files stay locked until then.".into()),
            self.top(Some(Step::How(plan.disk.clone())), theme, cx),
            body.into_any_element(),
            theme,
        )
    }

    fn confirm_card(&mut self, plan: &Plan, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ready = self.erasing.as_ref().is_none_or(|name| name.matches(cx));
        let typed = self.erasing.as_mut().map(|name| name.field(theme, window, cx));
        let Plan { disk, choice, how, size } = plan;
        let size = *size;
        let itself = self.unlocks_itself();
        let no_secure_boot = self.probe.as_ref().is_some_and(|p| p.tpm && !p.secure_boot);
        let line = |glyph: &'static str, text: String| {
            div()
                .flex()
                .gap_3()
                .text_size(px(14.))
                .child(icon(glyph).size(px(14.)).mt(px(2.)).flex_none().text_color(theme.mist))
                .child(div().flex_1().min_w_0().child(text))
        };
        let disk_line = if choice.erases {
            choice.detail.clone()
        } else {
            format!("innaticalOS gets {} on {}. {}", bytes(size as f64), disk.name(), choice.detail)
        };
        let lock_line = if itself {
            "The disk is encrypted and unlocks itself on this computer. You'll get a recovery key in case that ever stops working."
        } else if no_secure_boot {
            "The disk is encrypted and unlocks with your password when the computer starts. If you'd rather have it unlock itself, turn on Secure Boot in this PC's firmware settings, then start the installer again. You'll also get a recovery key."
        } else {
            "The disk is encrypted and unlocks with your password when the computer starts. You'll also get a recovery key."
        };
        let backup = match how {
            How::Shrink { partition, .. } => {
                let name = disk.partitions.iter().find(|p| &p.path == partition).map_or_else(|| disk.name(), Partition::name);
                Some(format!("Back up anything important on {name} first. If the power cuts out while it's being resized, its files could be lost."))
            }
            _ => None,
        };
        let (path, how) = (disk.path.clone(), how.clone());
        let body = div()
            .flex()
            .flex_col()
            .gap_6()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(line("hard-drive", disk_line))
                    .child(line("lock", lock_line.into()))
                    .children(backup.map(|text| line("triangle-exclamation", text))),
            )
            .children(self.problem.clone().map(|p| problem(p, theme)))
            .children(typed)
            .child(
                button(
                    "installer-start",
                    if choice.erases { "Erase and install" } else { "Install" },
                    if choice.erases { Variant::Destructive } else { Variant::Primary },
                    Size::Large,
                    theme,
                )
                .w_full()
                .disabled(!ready)
                .when(ready, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| this.start(path.clone(), how.clone(), cx)))
                }),
            )
            .when(self.setup, |el| {
                el.child(
                    text_button("installer-leave", "Restart without installing", theme)
                        .on_click(cx.listener(|this, _, _, cx| this.send(json!({ "type": "reboot" }), cx))),
                )
            });
        let title = if choice.erases { format!("Erase {}?", disk.name()) } else { "Ready to install".into() };
        let back = if itself { Step::How(disk.clone()) } else { Step::Password(plan.clone()) };
        card(title, None, self.top(Some(back), theme, cx), body.into_any_element(), theme)
    }

    fn recovery_card(&self, code: &str, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let body = div()
            .flex()
            .flex_col()
            .gap_6()
            .child(recovery_words(code, theme))
            .child(wrote_down(self.saved, theme, cx.listener(|this, _, _, cx| {
                this.saved = !this.saved;
                cx.notify();
            })))
            .child(
                button("installer-recovery", "Continue", Variant::Primary, Size::Large, theme)
                    .w_full()
                    .disabled(!self.saved)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.saved {
                            this.go(Step::Done, cx);
                        }
                    })),
            );
        card(
            "Save your recovery key",
            Some(if self.unlocks_itself() {
                "If this computer ever can't unlock its disk by itself, for example after a firmware update, you'll need these 8 words. Write them down in order and keep them somewhere safe.".into()
            } else {
                "If your password ever doesn't unlock the disk, you'll need these 8 words. Write them down in order and keep them somewhere safe.".into()
            }),
            self.top(None, theme, cx),
            body.into_any_element(),
            theme,
        )
    }
}

fn mok_steps(theme: &Theme) -> AnyElement {
    let steps = [
        "When it restarts, a blue screen asks about a key. Press any key, then choose Enroll MOK.",
        "Choose Continue, then Yes.",
        "Type inn in lowercase as the password, then choose Reboot. Nothing shows while you type.",
    ];
    div()
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .rounded(px(16.))
        .bg(theme.raised)
        .text_size(px(14.))
        .child(div().font_weight(FontWeight::MEDIUM).child("One more step on the next start"))
        .children(steps.into_iter().enumerate().map(|(n, text)| {
            div()
                .flex()
                .gap_3()
                .child(div().flex_none().w(px(16.)).text_color(theme.mist).child(format!("{}.", n + 1)))
                .child(div().flex_1().min_w_0().child(text))
        }))
        .child(div().text_color(theme.mist).child("This lets the computer trust innaticalOS's boot files. It only happens once."))
        .into_any_element()
}

fn choice(id: SharedString, selected: bool, disabled: bool, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    let hover = theme.foreground.alpha(0.3);
    div()
        .id(id)
        .flex()
        .w_full()
        .items_center()
        .gap_4()
        .p_4()
        .rounded(px(16.))
        .border_1()
        .bg(theme.raised)
        .border_color(if selected { theme.primary } else { theme.raised })
        .when(!selected && !disabled, |el| el.cursor_pointer().hover(move |s| s.border_color(hover)))
        .when(disabled, |el| el.opacity(0.5))
}

impl Render for Installer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        if self.focus_passphrase {
            self.focus_passphrase = false;
            let focus = self.passphrase.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        }
        if self.focus_password {
            self.focus_password = false;
            let focus = self.password.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        }
        let step = self.step.clone();
        let mut story = None;
        let content = match &step {
            Step::Welcome => {
                let mac = self.probe.as_ref().is_some_and(|p| p.disks.iter().any(|d| d.mac));
                story = Some((
                    "Your computer, minus the junk.",
                    if mac {
                        "Encrypted from the first boot, kept up to date on its own, and ready for the Linux apps you already use. Install it next to macOS, or try it straight from the USB."
                    } else {
                        "Encrypted from the first boot, kept up to date on its own, and ready for the Linux apps you already use. Install it next to Windows, or try it straight from the USB."
                    },
                ));
                let body = div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(
                        button("installer-continue", "Continue", Variant::Primary, Size::Large, &theme)
                            .w_full()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.scan(cx);
                                this.go(Step::Disk, cx);
                            })),
                    )
                    .child(
                        text_button("installer-try", "Try it first without installing", &theme)
                            .on_click(cx.listener(|this, _, _, cx| this.send(json!({ "type": "mode", "mode": "try" }), cx))),
                    )
                    .when(!self.setup, |el| {
                        el.child(text_button("installer-repair", "Repair or update an installed system", &theme).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.scan(cx);
                                this.go(Step::Repair, cx);
                            },
                        )))
                    })
                    .children(self.problem.clone().map(|p| problem(p, &theme)));
                card(
                    "Install innaticalOS",
                    Some("It takes about ten minutes. Pick a disk now, and you'll set up your account after it restarts.".into()),
                    Vec::new(),
                    body.into_any_element(),
                    &theme,
                )
            }
            Step::Disk => self.disk_card(&theme, cx),
            Step::How(disk) => self.how_card(disk, &theme, cx),
            Step::Password(plan) => self.password_card(plan, &theme, cx),
            Step::Confirm(plan) => self.confirm_card(plan, &theme, window, cx),
            Step::Repair => self.repair_list_card(&theme, cx),
            Step::RepairOf(install) => self.repair_card(install, &theme, cx),
            Step::Installing => {
                let progress = self.status.as_ref().map_or(0., |s| s.progress).clamp(0., 1.) as f32;
                let label = self.status.as_ref().and_then(|s| s.step.clone()).unwrap_or_else(|| "Starting".into());
                let body = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .h(px(8.))
                            .rounded_full()
                            .overflow_hidden()
                            .bg(theme.raised)
                            .child(div().h_full().w(gpui::relative(progress)).rounded_full().bg(theme.primary)),
                    )
                    .child(div().text_size(px(14.)).text_color(theme.mist).child(label));
                let title = match self.kind() {
                    "update" => "Updating innaticalOS",
                    "repair" => "Repairing innaticalOS",
                    _ => "Installing innaticalOS",
                };
                card(title, Some(if self.setup { "Keep this computer on and plugged in until it's done." } else { "Keep the USB in until it's done." }.into()), self.top(None, &theme, cx), body.into_any_element(), &theme)
            }
            Step::Recovery => match self.status.as_ref().and_then(|s| s.recovery_key.clone()) {
                Some(code) => self.recovery_card(&code, &theme, cx),
                None => div().into_any_element(),
            },
            Step::Done => {
                let body = div()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .child(icon("circle-check").size(px(40.)).text_color(theme.primary))
                    .children(self.problem.clone().map(|p| problem(p, &theme)))
                    .when(self.status.as_ref().is_some_and(|s| s.mok), |el| el.child(mok_steps(&theme)))
                    .child(
                        button("installer-restart", "Restart", Variant::Primary, Size::Large, &theme)
                            .w_full()
                            .on_click(cx.listener(|this, _, _, cx| this.send(json!({ "type": "reboot" }), cx))),
                    );
                let (title, intro) = match self.kind() {
                    "update" => ("innaticalOS is updated", "Take out the USB, then restart."),
                    "repair" => ("innaticalOS is repaired", "Take out the USB, then restart."),
                    _ if self.setup => ("innaticalOS is installed", "Restart, and you'll set up your account next."),
                    _ => ("innaticalOS is installed", "Take out the USB, then restart. You'll set up your account next."),
                };
                card(
                    title,
                    Some(intro.into()),
                    self.top(None, &theme, cx),
                    body.into_any_element(),
                    &theme,
                )
            }
        };
        let choosing = !matches!(step, Step::Installing | Step::Recovery | Step::Done);
        let (toggle, pick) = (cx.entity().downgrade(), cx.entity().downgrade());
        let keyboard = choosing.then(|| {
            keyboard_picker(
                &self.keyboard,
                self.keyboard_open,
                &theme,
                move |open, _, cx| {
                    let _ = toggle.update(cx, |this, cx| {
                        this.keyboard_open = open;
                        cx.notify();
                    });
                },
                move |layout, _, cx| {
                    let _ = pick.update(cx, |this, cx| {
                        this.pick_keyboard(layout.to_string(), cx);
                        for input in [&this.password, &this.again] {
                            input.update(cx, |input, cx| input.clear(cx));
                        }
                    });
                },
            )
        });
        page_with(px(0.), keyboard, content, story, window, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disk(size: u64, table: &str) -> Disk {
        Disk { path: "/dev/sda".into(), size, table: Some(table.into()), ..Default::default() }
    }

    #[test]
    fn an_empty_disk_offers_only_erase() {
        let Options { found, blocked, .. } = options(&disk(256 * GIB, "gpt"), 32 * GIB, &HashMap::new());
        assert_eq!(found.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["erase"]);
        assert!(blocked.is_empty());
    }

    #[test]
    fn goes_straight_to_the_space_the_setup_app_made() {
        let mut d = disk(512 * GIB, "gpt");
        d.keep = true;
        d.free = vec![Gap { start: 2 * GIB, size: 60 * GIB }, Gap { start: 300 * GIB, size: 100 * GIB }];
        d.partitions = vec![
            Partition { path: "/dev/sda1".into(), start: GIB, size: GIB / 2, fstype: Some("vfat".into()), esp: true, ..Default::default() },
            Partition { path: "/dev/sda4".into(), start: 400 * GIB, size: 3 * GIB, fstype: Some("vfat".into()), setup: true, ..Default::default() },
        ];
        assert!(options(&d, 20 * GIB, &HashMap::new()).found.iter().all(|c| !c.erases));
        let mut probe = Probe { efi: true, min: 20 * GIB, setup: Some("id".into()), disks: vec![disk(GIB * 512, "gpt"), d], ..Default::default() };
        let Some(Plan { how, size, .. }) = prepared(&probe) else { panic!() };
        assert!(how == How::Free { start: 300 * GIB } && size == 100 * GIB);
        probe.setup = None;
        assert!(prepared(&probe).is_none());
    }

    #[test]
    fn a_small_disk_offers_nothing() {
        assert!(options(&disk(16 * GIB, "gpt"), 32 * GIB, &HashMap::new()).found.is_empty());
    }

    #[test]
    fn free_space_and_shrinkable_partitions_are_offered_on_gpt() {
        let mut d = disk(512 * GIB, "gpt");
        d.systems = vec!["Windows".into()];
        d.free = vec![Gap { start: 1, size: 100 * GIB }, Gap { start: 2, size: GIB }];
        d.partitions = vec![
            Partition { path: "/dev/sda1".into(), size: GIB / 2, fstype: Some("vfat".into()), esp: true, ..Default::default() },
            Partition { path: "/dev/sda2".into(), size: 400 * GIB, system: Some("Windows".into()), shrink_to: Some(100 * GIB), ..Default::default() },
        ];
        let found = options(&d, 32 * GIB, &HashMap::new()).found;
        let ids: Vec<_> = found.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["erase", "free-1", "shrink-/dev/sda2"]);
        assert_eq!(found[2].range, Some((33 * GIB, 300 * GIB)));
        assert_eq!(found[2].title, "Install next to Windows");
    }

    #[test]
    fn bitlocker_blocks_shrinking() {
        let mut d = disk(512 * GIB, "gpt");
        d.partitions = vec![Partition { path: "/dev/sda2".into(), size: 400 * GIB, blocked: Some("bitlocker".into()), ..Default::default() }];
        let Options { found, blocked, .. } = options(&d, 32 * GIB, &HashMap::new());
        assert_eq!(found.len(), 1);
        assert_eq!(blocked.len(), 1);
    }

    #[test]
    fn explains_why_a_system_cant_be_shrunk() {
        let mut d = disk(512 * GIB, "gpt");
        d.partitions = vec![
            Partition { path: "/dev/sda3".into(), size: 400 * GIB, system: Some("Windows".into()), blocked: Some("hibernated".into()), ..Default::default() },
            Partition { path: "/dev/sda4".into(), size: 60 * GIB, label: Some("fedora".into()), shrink_to: Some(50 * GIB), ..Default::default() },
        ];
        let Options { found, blocked, .. } = options(&d, 32 * GIB, &HashMap::new());
        assert_eq!(found.len(), 1);
        assert!(blocked[0].starts_with("Windows didn't fully shut down"));
        assert!(blocked[1].starts_with("fedora doesn't have enough free space"));
    }

    #[test]
    fn mbr_disks_only_offer_erase() {
        let mut d = disk(512 * GIB, "dos");
        d.free = vec![Gap { start: 1, size: 100 * GIB }];
        assert_eq!(options(&d, 32 * GIB, &HashMap::new()).found.len(), 1);
    }

    #[test]
    fn encrypted_partitions_ask_to_unlock_then_offer_shrinking() {
        let mut d = disk(512 * GIB, "gpt");
        d.partitions = vec![Partition { path: "/dev/sda3".into(), size: 400 * GIB, label: Some("fedora".into()), blocked: Some("encrypted".into()), ..Default::default() }];
        let locked = options(&d, 32 * GIB, &HashMap::new());
        assert_eq!(locked.found.len(), 1);
        assert_eq!(locked.locked, [("/dev/sda3".to_owned(), "fedora".to_owned())]);

        let unlocked = options(&d, 32 * GIB, &HashMap::from([("/dev/sda3".to_owned(), Some(100 * GIB))]));
        assert!(unlocked.locked.is_empty());
        assert_eq!(unlocked.found[1].id, "shrink-/dev/sda3");
        assert_eq!(unlocked.found[1].range, Some((33 * GIB + ESP, 300 * GIB)));

        let full = options(&d, 32 * GIB, &HashMap::from([("/dev/sda3".to_owned(), None)]));
        assert_eq!(full.found.len(), 1);
        assert!(full.blocked[0].starts_with("fedora doesn't have enough free space"));
    }

    #[test]
    fn passphrases_are_sent_only_when_present() {
        let plain = How::Shrink { partition: "/dev/sda3".into(), size: GIB, passphrase: None };
        assert!(serde_json::to_value(&plain).unwrap().get("passphrase").is_none());
        let locked = How::Shrink { partition: "/dev/sda3".into(), size: GIB, passphrase: Some("pw".into()) };
        assert_eq!(serde_json::to_value(&locked).unwrap()["passphrase"], "pw");
    }
}
