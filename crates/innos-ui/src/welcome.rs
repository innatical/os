use std::{rc::Rc, time::Duration};

use api::{Machine, MachineChange, Pairing};
use gpui::{
    AnyElement, App, AppContext, Bounds, Context, Entity, Focusable, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Task,
    Window, canvas, div, fill, point, prelude::FluentBuilder, px, size,
};

use crate::{
    DISPLAY, MONO,
    backdrop::{backdrop, wordmark},
    color::Color,
    errors::error_text,
    parts::problem,
    apps::settings::appearance::ACCENTS,
    select::Select,
    session::Session,
    theme::{Accent, Theme},
    widgets::{Disable, Size, TextInput, Variant, button, checkbox, icon},
    zonemap::{self, MapView, ZoneMap},
};

const STEPS: [&str; 5] = ["Terms", "Account", "Region", "Appearance", "innatical Cloud"];
const TERMS: &str = include_str!("terms.md");
const TERMS_VERSION: &str = "2026-12-06";
pub(crate) const KEYBOARDS: [(&str, &str); 24] = [
    ("us", "English (US)"),
    ("gb", "English (UK)"),
    ("ca", "French (Canada)"),
    ("de", "German"),
    ("ch", "Swiss German"),
    ("fr", "French"),
    ("be", "Belgian"),
    ("nl", "Dutch"),
    ("es", "Spanish"),
    ("latam", "Spanish (Latin America)"),
    ("pt", "Portuguese"),
    ("br", "Portuguese (Brazil)"),
    ("it", "Italian"),
    ("se", "Swedish"),
    ("no", "Norwegian"),
    ("dk", "Danish"),
    ("fi", "Finnish"),
    ("pl", "Polish"),
    ("cz", "Czech"),
    ("hu", "Hungarian"),
    ("tr", "Turkish"),
    ("ru", "Russian"),
    ("ua", "Ukrainian"),
    ("jp", "Japanese"),
];

pub(crate) fn hostname(typed: &str) -> String {
    let typed = typed.trim().to_lowercase();
    let raw = if typed.is_empty() { "innatical-pc".to_owned() } else { typed };
    let cleaned: String = raw.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let cleaned = cleaned.trim_matches('-');
    let cleaned: String = cleaned.chars().take(63).collect();
    if cleaned.is_empty() { "innatical-pc".into() } else { cleaned.trim_end_matches('-').to_owned() }
}

#[derive(Clone, Copy, PartialEq)]
enum Step {
    Start,
    Terms,
    Account,
    Region,
    Appearance,
    Cloud,
    Pairing,
}

type Done = Rc<dyn Fn(&mut Window, &mut App)>;
type Account = Rc<dyn Fn(String)>;

pub struct Welcome {
    code: String,
    step: Step,
    username: Entity<TextInput>,
    password: Entity<TextInput>,
    again: Entity<TextInput>,
    computer: Entity<TextInput>,
    agreed: bool,
    machine: Option<Machine>,
    zone: String,
    zone_search: Entity<TextInput>,
    zone_map: Option<Rc<ZoneMap>>,
    zone_hover: Option<usize>,
    keyboard: String,
    keyboard_open: bool,
    dark: bool,
    accent: &'static str,
    pending: bool,
    problem: Option<SharedString>,
    pairing: Option<Pairing>,
    fingerprint: Option<String>,
    on_account: Account,
    on_done: Done,
    focused: bool,
    _work: Option<Task<()>>,
}

impl Welcome {
    pub fn new(
        code: String,
        on_account: impl Fn(String) + 'static,
        on_done: impl Fn(&mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        let username = cx.new(TextInput::new);
        let password = cx.new(|cx| TextInput::new(cx).secret());
        let again = cx.new(|cx| TextInput::new(cx).secret());
        let computer = cx.new(|cx| TextInput::new(cx).placeholder("innatical-pc"));
        let zone_search = cx.new(|cx| TextInput::new(cx).placeholder("Search cities").leading("magnifying-glass"));
        cx.observe(&zone_search, |_, _, cx| cx.notify()).detach();
        let fields = [username.clone(), computer.clone(), password.clone(), again.clone()];
        let this = cx.entity().downgrade();
        for (index, input) in fields.iter().enumerate() {
            cx.observe(input, |_, _, cx| cx.notify()).detach();
            let next = fields[(index + 1) % fields.len()].downgrade();
            let this = this.clone();
            input.update(cx, |input, _| {
                input.on_submit(move |window, cx| {
                    let _ = this.update(cx, |this, cx| this.create(window, cx));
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
            code,
            step: Step::Start,
            username,
            password,
            again,
            computer,
            agreed: false,
            machine: None,
            zone: String::new(),
            zone_search,
            zone_map: None,
            zone_hover: None,
            keyboard: "us".into(),
            keyboard_open: false,
            dark: true,
            accent: "inndigo",
            pending: false,
            problem: None,
            pairing: None,
            fingerprint: None,
            on_account: Rc::new(on_account),
            on_done: Rc::new(on_done),
            focused: false,
            _work: None,
        }
    }

    fn go(&mut self, step: Step, cx: &mut Context<Self>) {
        self.step = step;
        self.problem = None;
        self.pending = false;
        self.focused = false;
        self._work = None;
        if step == Step::Pairing {
            self.pairing = None;
            self.fingerprint = None;
            self.pair(cx);
        }
        if step == Step::Region && self.machine.is_none() {
            self.load_machine(cx);
        }
        cx.notify();
    }

    fn hostname(&self, cx: &App) -> String {
        hostname(self.computer.read(cx).value())
    }

    fn load_machine(&mut self, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        self._work = Some(cx.spawn(async move |this, cx| {
            let found = api.machine().await;
            let _ = this.update(cx, |this, cx| {
                match found {
                    Ok(machine) => {
                        this.zone = machine.timezone.clone();
                        this.zone_map = Some(Rc::new(ZoneMap::new(&machine.timezones)));
                        if !machine.keyboard.is_empty() {
                            this.keyboard = machine.keyboard.clone();
                        }
                        this.machine = Some(machine);
                    }
                    Err(error) => this.problem = Some(error_text(&error).into()),
                }
                cx.notify();
            });
        }));
    }

    fn save_machine(&mut self, change: MachineChange, next: Step, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        self.pending = true;
        self.problem = None;
        cx.notify();
        self._work = Some(cx.spawn(async move |this, cx| {
            let result = api.set_machine(&change).await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(()) => this.go(next, cx),
                Err(error) => {
                    this.pending = false;
                    this.problem = Some(error_text(&error).into());
                    cx.notify();
                }
            });
        }));
    }

    fn pick_keyboard(&mut self, layout: String, cx: &mut Context<Self>) {
        crate::shell::send(serde_json::json!({ "type": "keyboard_layout", "layout": layout }), cx);
        self.keyboard = layout;
        self.keyboard_open = false;
        cx.notify();
    }

    fn preview(&mut self, cx: &mut Context<Self>) {
        let accent = Accent::named(self.accent);
        crate::prefs::preview_onboarding(Theme::new(accent, self.dark), cx);
        cx.notify();
    }

    fn finish_look(&mut self, cx: &mut Context<Self>) {
        let (dark, accent) = (self.dark, self.accent);
        crate::prefs::set_mode(if dark { crate::prefs::Mode::Dark } else { crate::prefs::Mode::Light }, cx);
        crate::prefs::set_look(|look| look.accent = accent.into(), cx);
        self.go(Step::Cloud, cx);
    }

    fn mismatch(&self, cx: &App) -> bool {
        let again = self.again.read(cx).value();
        !again.is_empty() && again != self.password.read(cx).value()
    }

    fn ready(&self, cx: &App) -> bool {
        let password = self.password.read(cx).value();
        !self.pending
            && !self.username.read(cx).value().trim().is_empty()
            && password.chars().count() >= 12
            && self.again.read(cx).value() == password
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ready(cx) {
            return;
        }
        let username = self.username.read(cx).value().trim().to_lowercase();
        let password = self.password.read(cx).value().to_owned();
        let hostname = self.hostname(cx);
        let (api, code) = (cx.global::<Session>().api.clone(), self.code.clone());
        self.pending = true;
        self.problem = None;
        cx.notify();
        self._work = Some(cx.spawn_in(window, async move |this, cx| {
            let result = api.setup(&code, &username, &password).await;
            if result.is_ok() {
                let change = MachineChange { hostname: Some(hostname), terms: Some(TERMS_VERSION.into()), ..Default::default() };
                let _ = api.set_machine(&change).await;
            }
            let _ = this.update(cx, |this, cx| match result {
                Ok(token) => {
                    (this.on_account)(token);
                    this.go(Step::Region, cx);
                }
                Err(error) => {
                    this.pending = false;
                    this.problem = Some(error_text(&error).into());
                    cx.notify();
                }
            });
        }));
    }

    fn pair(&mut self, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        self._work = Some(cx.spawn(async move |this, cx| {
            match api.pair().await {
                Ok(view) => {
                    let pending = view.pairing.as_ref().is_some_and(|p| p.status == "pending");
                    let _ = this.update(cx, |this, cx| {
                        this.pairing = view.pairing;
                        this.fingerprint = view.fingerprint;
                        cx.notify();
                    });
                    if !pending {
                        return;
                    }
                }
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        this.problem = Some(error_text(&error).into());
                        cx.notify();
                    });
                    return;
                }
            }
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let Ok(view) = api.remote().await else { continue };
                let keep = this.update_in(cx, |this, window, cx| {
                    if view.link.is_some() {
                        (this.on_done.clone())(window, cx);
                        return false;
                    }
                    if let Some(pairing) = view.pairing {
                        this.pairing = Some(pairing);
                        cx.notify();
                    }
                    this.pairing.as_ref().is_some_and(|p| p.status == "pending")
                });
                if !matches!(keep, Ok(true)) {
                    break;
                }
            }
        }));
    }

    fn back_from_pairing(&mut self, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        cx.background_spawn(async move {
            let _ = api.cancel_pairing().await;
        })
        .detach();
        self.go(Step::Cloud, cx);
    }

    fn confirm(&mut self, account: String, window: &mut Window, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        self.pending = true;
        self.problem = None;
        cx.notify();
        self._work = Some(cx.spawn_in(window, async move |this, cx| {
            let result = api.confirm_pairing(&account).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.pending = false;
                match result {
                    Ok(_) => (this.on_done.clone())(window, cx),
                    Err(error) => this.problem = Some(error_text(&error).into()),
                }
                cx.notify();
            });
        }));
    }

    fn done(&self, window: &mut Window, cx: &mut App) {
        (self.on_done.clone())(window, cx);
    }

    fn account_body(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let ready = self.ready(cx);
        let mismatch = self.mismatch(cx);
        div()
            .flex()
            .flex_col()
            .gap_5()
            .child(field("Username", self.username.clone(), None))
            .child(field("Computer name", self.computer.clone(), Some(("How this computer shows up on your network.", theme.mist))))
            .child(field("Password", self.password.clone(), Some(("At least 12 characters.", theme.mist))))
            .child(field(
                "Password again",
                self.again.clone(),
                mismatch.then_some(("The passwords don't match.", theme.destructive)),
            ))
            .children(self.problem.clone().map(|p| problem(p, theme)))
            .child(
                button("welcome-continue", "Continue", Variant::Primary, Size::Large, theme)
                    .w_full()
                    .when(!ready, |el| el.opacity(0.5).cursor_default())
                    .on_click(cx.listener(|this, _, window, cx| this.create(window, cx))),
            )
            .into_any_element()
    }

    fn terms_body(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let agreed = self.agreed;
        div()
            .flex()
            .flex_col()
            .gap_5()
            .child(
                div()
                    .id("terms-text")
                    .h(px(280.))
                    .overflow_y_scroll()
                    .p_4()
                    .rounded(px(16.))
                    .bg(theme.raised)
                    .text_size(px(14.))
                    .child(crate::apps::native::markdown(TERMS, theme)),
            )
            .child(
                div()
                    .id("terms-agree")
                    .flex()
                    .items_start()
                    .gap_3()
                    .text_size(px(14.))
                    .font_weight(FontWeight::MEDIUM)
                    .cursor_pointer()
                    .child(checkbox("terms-box", agreed, theme.primary, theme).mt(px(1.)))
                    .child("I agree to the innatical Terms of Use.")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.agreed = !this.agreed;
                        cx.notify();
                    })),
            )
            .child(
                button("terms-continue", "Continue", Variant::Primary, Size::Large, theme)
                    .w_full()
                    .disabled(!agreed)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.agreed {
                            this.go(Step::Account, cx);
                        }
                    })),
            )
            .into_any_element()
    }

    fn region_body(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(machine) = &self.machine else {
            let waiting = div().text_color(theme.mist).child("Looking up this computer's settings…");
            return div().flex().flex_col().gap_4().child(waiting).children(self.problem.clone().map(|p| problem(p, theme))).into_any_element();
        };
        let query = self.zone_search.read(cx).value().trim().to_lowercase().replace(' ', "_");
        let label = |zone: &str| zone.replace('_', " ").replace('/', " / ");
        let matches: Vec<String> = if query.is_empty() {
            Vec::new()
        } else {
            machine.timezones.iter().filter(|zone| zone.to_lowercase().contains(&query)).take(5).cloned().collect()
        };
        let hover = theme.foreground.alpha(0.05);
        let mut list = div().flex().flex_col().gap_1();
        for zone in matches.iter().cloned() {
            let current = zone == self.zone;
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
                    .when(current, |el| el.child(icon("check").size(px(12.)).text_color(theme.primary)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.zone = pick.clone();
                        cx.notify();
                    })),
            );
        }
        let mut keyboard = Select::new(
            "keyboard",
            KEYBOARDS.iter().map(|(code, name)| (SharedString::from(*code), SharedString::from(*name))).collect(),
            self.keyboard.clone(),
        );
        keyboard.open = self.keyboard_open;
        keyboard.width = 352.;
        let (toggle, pick) = (cx.entity().downgrade(), cx.entity().downgrade());
        let keyboard = keyboard.render(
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
        let heading = |text: &'static str| div().text_size(px(14.)).line_height(px(14.)).font_weight(FontWeight::MEDIUM).child(text);
        div()
            .flex()
            .flex_col()
            .gap_5()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(heading("Time zone"))
                    .child(self.zone_globe(&matches, theme, cx))
                    .child(self.zone_search.clone())
                    .when(!matches.is_empty(), |el| el.child(list)),
            )
            .child(div().flex().flex_col().gap_2().child(heading("Keyboard")).child(keyboard))
            .children(self.problem.clone().map(|p| problem(p, theme)))
            .child(
                button("region-continue", "Continue", Variant::Primary, Size::Large, theme)
                    .w_full()
                    .disabled(self.pending)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.pending {
                            return;
                        }
                        let change = MachineChange {
                            timezone: Some(this.zone.clone()).filter(|z| !z.is_empty()),
                            keyboard: Some(this.keyboard.clone()),
                            ..Default::default()
                        };
                        this.save_machine(change, Step::Appearance, cx);
                    })),
            )
            .into_any_element()
    }

    fn zone_globe(&self, matches: &[String], theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(map) = self.zone_map.clone() else {
            return div().into_any_element();
        };
        let shown = self.zone_hover.and_then(|i| map.zones.get(i)).map_or(self.zone.clone(), |z| z.name.clone());
        let (city, region) = zonemap::city(&shown);
        let marks = matches.iter().filter_map(|m| map.find(m)).collect();
        let view = MapView { map, selected: self.zone.clone(), hover: self.zone_hover, marks };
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
                    this.zone = zone;
                    cx.notify();
                });
            },
        );
        let caption = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .px_1()
            .text_size(px(14.))
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap_2()
                    .min_w_0()
                    .child(div().truncate().font_weight(FontWeight::MEDIUM).child(city))
                    .child(div().truncate().text_size(px(12.)).text_color(theme.mist).child(region)),
            )
            .children(zonemap::clock(&shown).map(|time| div().flex_none().text_color(theme.mist).child(time)));
        div()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .rounded(px(20.))
            .border_1()
            .border_color(theme.line)
            .bg(theme.primary.alpha(0.04))
            .child(picture)
            .child(caption)
            .into_any_element()
    }

    fn appearance_body(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mode = |id: &'static str, name: &'static str, dark: bool, current: bool| {
            let (paper, ink) = if dark { (Color::hex(0x0b0f19), Color::hex(0x2a3142)) } else { (Color::hex(0xf4f6fa), Color::hex(0xd6dbe3)) };
            div()
                .id(id)
                .flex()
                .flex_col()
                .flex_1()
                .gap_2()
                .p_2()
                .rounded(px(18.))
                .border_2()
                .border_color(if current { theme.primary } else { theme.line })
                .cursor_pointer()
                .child(
                    div()
                        .h(px(72.))
                        .rounded(px(12.))
                        .bg(paper)
                        .p_2()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().w(px(48.)).h(px(8.)).rounded_full().bg(theme.primary))
                        .child(div().w(px(72.)).h(px(6.)).rounded_full().bg(ink))
                        .child(div().w(px(56.)).h(px(6.)).rounded_full().bg(ink)),
                )
                .child(div().text_center().text_size(px(14.)).font_weight(FontWeight::MEDIUM).child(name))
        };
        let mut accents = div().flex().flex_wrap().gap_3();
        for (id, name, accent) in ACCENTS {
            let current = self.accent == id;
            accents = accents.child(
                div()
                    .id(id)
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .cursor_pointer()
                    .child(
                        div()
                            .size(px(36.))
                            .rounded_full()
                            .bg(accent.color)
                            .border_2()
                            .border_color(if current { theme.foreground } else { accent.color }),
                    )
                    .child(div().text_size(px(12.)).text_color(if current { theme.foreground } else { theme.mist }).child(name))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.accent = id;
                        this.preview(cx);
                    })),
            );
        }
        let heading = |text: &'static str| div().text_size(px(14.)).line_height(px(14.)).font_weight(FontWeight::MEDIUM).child(text);
        div()
            .flex()
            .flex_col()
            .gap_5()
            .child(
                div().flex().flex_col().gap_2().child(heading("Mode")).child(
                    div()
                        .flex()
                        .gap_3()
                        .child(mode("mode-dark", "Dark", true, self.dark).on_click(cx.listener(|this, _, _, cx| {
                            this.dark = true;
                            this.preview(cx);
                        })))
                        .child(mode("mode-light", "Light", false, !self.dark).on_click(cx.listener(|this, _, _, cx| {
                            this.dark = false;
                            this.preview(cx);
                        }))),
                ),
            )
            .child(div().flex().flex_col().gap_2().child(heading("Accent color")).child(accents))
            .child(
                button("look-continue", "Continue", Variant::Primary, Size::Large, theme)
                    .w_full()
                    .on_click(cx.listener(|this, _, _, cx| this.finish_look(cx))),
            )
            .into_any_element()
    }

    fn pairing_card(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let top = || vec![steps(&STEPS, 4, theme)];
        let back = text_button("pairing-back", "Back", theme).on_click(cx.listener(|this, _, _, cx| this.back_from_pairing(cx)));
        if let Some(account) = self.pairing.as_ref().filter(|p| p.status == "approved").and_then(|p| p.account.clone()) {
            let id = account.id.clone();
            let body = div()
                .flex()
                .flex_col()
                .gap_4()
                .child(
                    div()
                        .text_color(theme.mist)
                        .child("It'll be linked to ")
                        .child(div().text_color(theme.foreground).font_weight(FontWeight::BOLD).child(account.email.clone())),
                )
                .children(self.problem.clone().map(|p| problem(p, theme)))
                .child(
                    button("pairing-link", "Link", Variant::Primary, Size::Large, theme)
                        .w_full()
                        .when(self.pending, |el| el.opacity(0.5).cursor_default())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if !this.pending {
                                this.confirm(id.clone(), window, cx);
                            }
                        })),
                )
                .child(text_button("pairing-cancel", "Cancel", theme).on_click(cx.listener(|this, _, _, cx| this.back_from_pairing(cx))));
            return card("Link this computer?", None, top(), body.into_any_element(), theme);
        }
        let ended = self.pairing.as_ref().is_some_and(|p| p.status != "pending");
        let intro = self.pairing.as_ref().map(|_| "Scan the code, or open the address on your phone or computer, then approve this code.");
        let body: AnyElement = if self.problem.is_some() || ended {
            div()
                .flex()
                .flex_col()
                .gap_4()
                .child(problem(self.problem.clone().unwrap_or_else(|| "That request ended. Go back and try again.".into()), theme))
                .child(text_button("pairing-skip", "Skip for now", theme).on_click(cx.listener(|this, _, window, cx| this.done(window, cx))))
                .into_any_element()
        } else if let Some(pairing) = &self.pairing {
            let label = |text: &'static str| div().text_size(px(14.)).text_color(theme.mist).child(text);
            div()
                .flex()
                .items_center()
                .gap_5()
                .child(qr(&pairing.url, 144., theme))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .min_w_0()
                        .child(div().child(label("Code")).child(div().font_family(DISPLAY).text_size(px(30.)).child(pairing.code.clone())))
                        .children(self.fingerprint.clone().map(|f| {
                            div().child(label("Fingerprint")).child(div().font_family(MONO).text_size(px(14.)).child(f))
                        }))
                        .child(div().text_size(px(14.)).text_color(theme.mist).child(pairing.url.clone())),
                )
                .into_any_element()
        } else {
            div().text_color(theme.mist).child("Asking innatical Cloud for a code…").into_any_element()
        };
        card(
            "Approve on another device",
            intro.map(Into::into),
            top(),
            div().flex().flex_col().gap_4().child(body).child(back).into_any_element(),
            theme,
        )
    }
}

pub(crate) fn field(label: &'static str, input: Entity<TextInput>, note: Option<(&'static str, Color)>) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(div().text_size(px(14.)).line_height(px(14.)).font_weight(FontWeight::MEDIUM).child(label))
        .child(input)
        .children(note.map(|(text, color)| div().text_size(px(14.)).text_color(color).child(text)))
}

pub fn text_button(id: &'static str, label: &'static str, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    button(id, label, Variant::Ghost, Size::Default, theme).text_color(theme.mist).self_center()
}

pub(crate) fn qr(text: &str, side: f32, theme: &Theme) -> AnyElement {
    let frame = div().flex_none().size(px(side)).rounded(px(16.)).overflow_hidden().bg(theme.raised);
    let Ok(code) = qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::M) else {
        return frame.into_any_element();
    };
    let width = code.width();
    let colors = code.to_colors();
    let border = 3;
    let modules = (width + border * 2) as f32;
    let (ink, ground) = (theme.foreground, theme.raised);
    let in_eye = move |x: usize, y: usize| (x < 7 || x >= width - 7) && y < 7 || x < 7 && y >= width - 7;
    frame
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let cell = bounds.size.width / modules;
                    let at = |x: f32, y: f32| point(bounds.origin.x + cell * x, bounds.origin.y + cell * y);
                    let square = |x: f32, y: f32, side: f32| Bounds::new(at(x, y), size(cell * side, cell * side));
                    for (index, color) in colors.iter().enumerate() {
                        let (x, y) = (index % width, index / width);
                        if *color != qrcode::Color::Dark || in_eye(x, y) {
                            continue;
                        }
                        let (x, y) = ((x + border) as f32 + 0.08, (y + border) as f32 + 0.08);
                        window.paint_quad(fill(square(x, y, 0.84), ink).corner_radii(cell * 0.42));
                    }
                    for (x, y) in [(0, 0), (width - 7, 0), (0, width - 7)] {
                        let (x, y) = ((x + border) as f32, (y + border) as f32);
                        window.paint_quad(fill(square(x, y, 7.), ink).corner_radii(cell * 2.2));
                        window.paint_quad(fill(square(x + 1., y + 1., 5.), ground).corner_radii(cell * 1.4));
                        window.paint_quad(fill(square(x + 2., y + 2., 3.), ink).corner_radii(cell * 1.));
                    }
                },
            )
            .size_full(),
        )
        .into_any_element()
}

pub fn steps(names: &[&'static str], current: usize, theme: &Theme) -> AnyElement {
    let mut row = div().flex().items_center().gap_2().text_size(px(14.));
    for (index, name) in names.iter().enumerate() {
        let reached = index <= current;
        if index > 0 {
            row = row.child(div().h(px(1.)).min_w(px(12.)).flex_1().bg(if reached { theme.primary } else { theme.line }));
        }
        let badge = div()
            .flex()
            .size(px(24.))
            .items_center()
            .justify_center()
            .rounded_full()
            .text_size(px(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .bg(if reached { theme.primary } else { theme.raised })
            .text_color(if reached { Color::WHITE } else { theme.foreground });
        let badge = if index < current {
            badge.child(icon("check").size(px(11.)).text_color(Color::WHITE))
        } else {
            badge.child(format!("{}", index + 1))
        };
        row = row.child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .font_weight(FontWeight::MEDIUM)
                .when(index > current, |el| el.text_color(theme.foreground.alpha(0.6)))
                .child(badge)
                .when(index == current || names.len() <= 3, |el| el.child(*name)),
        );
    }
    row.into_any_element()
}

pub fn card(
    title: impl Into<SharedString>,
    intro: Option<SharedString>,
    top: Vec<AnyElement>,
    body: AnyElement,
    theme: &Theme,
) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap_6()
        .p_8()
        .rounded(px(32.))
        .border_1()
        .border_color(theme.line)
        .bg(theme.background)
        .children(top)
        .child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().font_family(DISPLAY).font_weight(FontWeight::EXTRA_BOLD).text_size(px(30.)).line_height(px(36.)).child(title.into()))
                .children(intro.map(|i| div().text_color(theme.mist).child(i))),
        )
        .child(body)
        .into_any_element()
}

pub fn page(
    content: AnyElement,
    story: Option<(&'static str, &'static str)>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    page_below(px(0.), content, story, window, cx)
}

pub fn page_below(
    top: gpui::Pixels,
    content: AnyElement,
    story: Option<(&'static str, &'static str)>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let theme = *cx.global::<Theme>();
    let main = match story.filter(|_| window.viewport_size().width >= px(1024.)) {
        Some((headline, text)) => div()
            .flex()
            .w_full()
            .max_w(px(1152.))
            .items_center()
            .gap_16()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap_8()
                    .child(div().max_w(px(520.)).font_family(DISPLAY).font_weight(FontWeight::EXTRA_BOLD).text_size(px(56.)).line_height(px(58.)).child(headline))
                    .child(div().max_w(px(384.)).text_size(px(18.)).line_height(px(29.)).text_color(theme.mist).child(text)),
            )
            .child(div().w(px(416.)).flex_none().child(content)),
        None => div().w_full().max_w(px(512.)).child(content),
    };
    div()
        .id("auth-screen")
        .size_full()
        .relative()
        .text_color(theme.foreground)
        .child(backdrop(window, cx))
        .child(
            div()
                .id("auth-scroll")
                .absolute()
                .inset_0()
                .flex()
                .flex_col()
                .overflow_y_scroll()
                .child(div().w_full().p_6().pt(px(24.) + top).child(div().w_full().max_w(px(1152.)).mx_auto().child(wordmark(Some("OS"), theme.accent.color))))
                .child(div().flex().flex_1().items_center().justify_center().px_6().pb(px(80.)).child(main)),
        )
        .into_any_element()
}

impl Render for Welcome {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        if !self.focused && self.step == Step::Account {
            self.focused = true;
            let focus = self.username.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        }
        let content = match self.step {
            Step::Start => card(
                "Welcome",
                Some("A few quick choices and it's ready. It takes about two minutes.".into()),
                Vec::new(),
                button("welcome-start", "Get started", Variant::Primary, Size::Large, &theme)
                    .w_full()
                    .on_click(cx.listener(|this, _, _, cx| this.go(Step::Terms, cx)))
                    .into_any_element(),
                &theme,
            ),
            Step::Terms => card(
                "Terms of Use",
                Some("Please read and accept these to keep going.".into()),
                vec![steps(&STEPS, 0, &theme)],
                self.terms_body(&theme, cx),
                &theme,
            ),
            Step::Account => card("Make your account", None, vec![steps(&STEPS, 1, &theme)], self.account_body(&theme, cx), &theme),
            Step::Region => card(
                "Time and keyboard",
                Some("Where you are and how you type.".into()),
                vec![steps(&STEPS, 2, &theme)],
                self.region_body(&theme, cx),
                &theme,
            ),
            Step::Appearance => card(
                "Make it yours",
                Some("Pick a look. You can change it any time in Settings.".into()),
                vec![steps(&STEPS, 3, &theme)],
                self.appearance_body(&theme, cx),
                &theme,
            ),
            Step::Cloud => card(
                "Link innatical Cloud?",
                Some("Reach this computer from anywhere, and sign in with your innatical ID. You can skip this.".into()),
                vec![steps(&STEPS, 4, &theme)],
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(
                        button("cloud-link", "Link innatical Cloud", Variant::Primary, Size::Large, &theme)
                            .w_full()
                            .on_click(cx.listener(|this, _, _, cx| this.go(Step::Pairing, cx))),
                    )
                    .child(text_button("cloud-skip", "Not now", &theme).on_click(cx.listener(|this, _, window, cx| this.done(window, cx))))
                    .into_any_element(),
                &theme,
            ),
            Step::Pairing => self.pairing_card(&theme, cx),
        };
        let story = (self.step == Step::Start).then_some((
            "Hello, new computer.",
            "A few quick choices and it's yours: your account, your time zone and keyboard, and a look you like.",
        ));
        page(content, story, window, cx)
    }
}
