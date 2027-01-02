use std::sync::{Arc, LazyLock};

use api::{Api, ApiError, SignedInDevice};
use gpui::{
    AnyElement, App, AppContext, Context, ElementId, Entity, FontWeight, Image, ImageFormat, IntoElement, ObjectFit, ParentElement,
    Render, SharedString, StatefulInteractiveElement, Styled, StyledImage, Window, div, img, prelude::FluentBuilder,
    px, svg,
};

use super::{
    kit::{GREEN, action, card, dot, item, line, moment, named, quiet},
    people::field,
};
use crate::{
    backdrop,
    color::Color,
    dialog,
    errors::error_text,
    parts::{display, problem, section},
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, icon},
};

pub const INNDIGO: Color = Color::hex(0x1e6feb);
const CORNER: f32 = 20.;
const SHOWN: usize = 5;

static SLOPES: LazyLock<Arc<Image>> = LazyLock::new(|| slopes(200., "translate(330 -15) scale(0.8)", 1.9, 0.55));
static TALL_SLOPES: LazyLock<Arc<Image>> = LazyLock::new(|| slopes(360., "translate(360 -30) scale(1.35)", 1.15, 0.32));

fn slopes(height: f32, place: &str, stroke: f32, strongest: f32) -> Arc<Image> {
    let lines: String = (0..14)
        .map(|index| {
            let (x, y) = (index as f32 * 24.8, index * 9);
            let strength = strongest *(1.0 - index as f32 * 0.068);
            format!(r#"<path d="{}" transform="translate({x} {y})" stroke-opacity="{strength}"/>"#, backdrop::SLOPE)
        })
        .collect();
    let blue = INNDIGO.css();
    let text = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 880 {height}" width="880" height="{height}">
        <defs><linearGradient id="fade" x1="0" y1="0" x2="0" y2="1"><stop offset="0.45" stop-color="{blue}" stop-opacity="0"/><stop offset="1" stop-color="{blue}"/></linearGradient></defs>
        <rect width="880" height="{height}" fill="{blue}"/>
        <g transform="{place}" fill="none" stroke="white" stroke-width="{stroke}">{lines}</g>
        <rect width="880" height="{height}" fill="url(#fade)"/></svg>"#
    );
    Arc::new(Image::from_bytes(ImageFormat::Svg, text.into_bytes()))
}

fn wordmark(product: &'static str) -> gpui::Div {
    const SIZE: f32 = 22.;
    const MARK: f32 = SIZE * 0.86;
    display(SIZE, SIZE)
        .flex()
        .flex_none()
        .items_center()
        .whitespace_nowrap()
        .child(
            svg()
                .path("icons/logo.svg")
                .w(px(MARK * 511. / 649.))
                .h(px(MARK))
                .mr(px(SIZE * 0.2))
                .text_color(gpui::white()),
        )
        .child(div().font_weight(FontWeight::MEDIUM).child("innatical"))
        .child(product)
}

/// Someone's innaticalID, drawn as a card.
pub fn id_card(title: impl Into<SharedString>, detail: Option<&'static str>, actions: Vec<AnyElement>) -> gpui::Div {
    brand_card("ID", None, title.into(), detail.map(Into::into), actions)
}

/// A card for one of innatical's own products, with an optional picture in its middle.
pub fn brand_card(
    product: &'static str,
    picture: Option<AnyElement>,
    title: SharedString,
    detail: Option<SharedString>,
    actions: Vec<AnyElement>,
) -> gpui::Div {
    let slopes = if picture.is_some() { &TALL_SLOPES } else { &SLOPES };
    div()
        .relative()
        .rounded(px(CORNER))
        .bg(INNDIGO)
        .text_color(gpui::white())
        .child(
            img((*slopes).clone())
                .absolute()
                .inset_0()
                .size_full()
                .rounded(px(CORNER))
                .object_fit(ObjectFit::Cover),
        )
        .child(
            div()
                .relative()
                .flex()
                .flex_col()
                .justify_between()
                .gap_8()
                .min_h(px(176.))
                .p_5()
                .child(wordmark(product))
                .children(picture)
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_end()
                        .justify_between()
                        .gap_4()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(200.))
                                .child(display(24., 30.).truncate().child(title))
                                .children(detail.map(|d| div().text_size(px(14.)).text_color(Color::WHITE.alpha(0.8)).child(d))),
                        )
                        .child(div().flex().flex_none().gap_2().children(actions)),
                ),
        )
}

/// The button that matters most on an [`id_card`].
pub fn main_button(id: impl Into<ElementId>, label: &'static str, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    button(id, label, Variant::Tinted(Color::WHITE.alpha(0.92)), Size::Default, theme).text_color(INNDIGO)
}

pub fn side_button(id: &'static str, label: &'static str, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    button(id, label, Variant::Tinted(Color::WHITE.alpha(0.18)), Size::Default, theme)
}

pub fn manage(theme: &Theme) -> AnyElement {
    side_button("innatical-id-manage", "Manage", theme)
        .on_click(|_, _, cx| cx.open_url("https://id.innatical.com"))
        .into_any_element()
}

struct Form {
    current: Entity<TextInput>,
    password: Entity<TextInput>,
    again: Entity<TextInput>,
}

/// How someone signs in to this server or computer, and where they have.
pub struct SigningIn {
    server: bool,
    has_password: bool,
    devices: Vec<SignedInDevice>,
    form: Option<Form>,
    changed: bool,
    all: bool,
    pending: bool,
    problem: Option<SharedString>,
}

impl SigningIn {
    pub fn new(server: bool, cx: &mut Context<Self>) -> Self {
        crate::sync::on(&["account"], cx, |this, cx| this.refresh(cx));
        let mut this = Self {
            server,
            has_password: false,
            devices: Vec::new(),
            form: None,
            changed: false,
            all: false,
            pending: false,
            problem: None,
        };
        this.refresh(cx);
        this
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        let server = self.server;
        cx.spawn(async move |this, cx| {
            let account = api.account().await;
            let devices = match server {
                true => api.signed_in_devices().await,
                false => Ok(Vec::new()),
            };
            let _ = this.update(cx, |this, cx| {
                if let Ok(account) = account {
                    this.has_password = account.has_password;
                }
                if let Ok(devices) = devices {
                    this.devices = devices;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn act(
        &mut self,
        cx: &mut Context<Self>,
        work: impl AsyncFnOnce(Api) -> Result<(), ApiError> + 'static,
        done: impl FnOnce(&mut Self) + 'static,
    ) {
        if self.pending {
            return;
        }
        let api = cx.global::<Session>().api.clone();
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = work(api).await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match result {
                    Ok(()) => {
                        done(this);
                        this.refresh(cx);
                    }
                    Err(error) => this.problem = Some(error_text(&error).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = |placeholder: &'static str, cx: &mut Context<Self>| {
            let input = cx.new(|cx| TextInput::new(cx).secret().placeholder(placeholder));
            cx.observe(&input, |_, _, cx| cx.notify()).detach();
            let this = cx.entity().downgrade();
            input.update(cx, |input, _| {
                input.on_submit(move |_, cx| {
                    let _ = this.update(cx, |this, cx| this.save(cx));
                })
            });
            input
        };
        let form = Form {
            current: input("Current password", cx),
            password: input("New password", cx),
            again: input("New password again", cx),
        };
        window.focus(&gpui::Focusable::focus_handle(form.current.read(cx), cx), cx);
        self.form = Some(form);
        self.changed = false;
        self.problem = None;
        cx.notify();
    }

    fn ready(&self, cx: &App) -> bool {
        self.form.as_ref().is_some_and(|form| {
            let password = form.password.read(cx).value();
            !form.current.read(cx).value().is_empty()
                && password.chars().count() >= 12
                && password == form.again.read(cx).value()
        })
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if !self.ready(cx) {
            return;
        }
        let Some(form) = &self.form else {
            return;
        };
        let current = form.current.read(cx).value().to_owned();
        let password = form.password.read(cx).value().to_owned();
        self.act(
            cx,
            async move |api| api.change_password(&current, &password).await.map(drop),
            |this| {
                this.form = None;
                this.changed = true;
            },
        );
    }

    fn password(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(form) = &self.form else {
            let change = action("password-change", "Change", theme)
                .on_click(cx.listener(|this, _, window, cx| this.open_form(window, cx)));
            let detail = self.changed.then_some(match self.server {
                true => "Changed. Your other devices were signed out.",
                false => "Changed",
            });
            return card(vec![item("Password", detail.map(Into::into), change, theme)], theme).into_any_element();
        };
        let (password, again) = (form.password.read(cx).value(), form.again.read(cx).value());
        let differs = !again.is_empty() && !password.starts_with(again);
        let cancel = button("password-cancel", "Cancel", Variant::Outline, Size::Default, theme)
            .disabled(self.pending)
            .on_click(cx.listener(|this, _, _, cx| {
                if !this.pending {
                    this.form = None;
                    this.problem = None;
                    cx.notify();
                }
            }));
        let save = button("password-save", "Change password", Variant::Primary, Size::Default, theme)
            .disabled(self.pending || !self.ready(cx))
            .on_click(cx.listener(|this, _, _, cx| this.save(cx)));
        let body = div()
            .flex()
            .flex_col()
            .gap_4()
            .max_w(px(420.))
            .p_4()
            .child(div().font_weight(FontWeight::MEDIUM).child("Password"))
            .child(field(&form.current, None, theme))
            .child(field(&form.password, Some("At least 12 characters"), theme))
            .child(field(&form.again, differs.then_some("The new passwords don't match"), theme))
            .child(div().flex().gap_2().child(save).child(cancel));
        card(vec![body.into_any_element()], theme).into_any_element()
    }

    fn device(&self, index: usize, device: &SignedInDevice, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let name = device.device.clone().unwrap_or_else(|| "Unknown device".into());
        let handheld = ["iPhone", "iPad", "Android"].iter().any(|kind| name.ends_with(kind));
        let detail = match (device.current, device.seen_at) {
            (true, _) => None,
            (false, Some(at)) => Some(format!("Last used {}", moment(at * 1000)).into()),
            (false, None) => None,
        };
        let row = line()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .justify_center()
                    .w(px(20.))
                    .child(icon(if handheld { "mobile" } else { "display" }).size(px(16.)).text_color(theme.mist)),
            )
            .child(named(name, detail, theme));
        if device.current {
            return row
                .child(div().flex().items_center().gap_2().child(dot(Color::hex(GREEN))).child(quiet("This device", theme)))
                .into_any_element();
        }
        let id = device.id.clone();
        let called = device.device.clone().unwrap_or_else(|| "this device".into());
        row.child(
            action(("device-out", index), "Sign out", theme).disabled(self.pending).on_click(cx.listener(
                move |_, _, _, cx| {
                    let (this, id) = (cx.entity().downgrade(), id.clone());
                    dialog::confirm(
                        format!("Sign out {called}?"),
                        "Whoever uses it has to sign in again.",
                        "Sign out",
                        move |_, cx| {
                            let id = id.clone();
                            let _ = this.update(cx, |this, cx| {
                                this.act(cx, async move |api| api.sign_out_device(&id).await.map(drop), |_| ())
                            });
                        },
                        cx,
                    );
                },
            )),
        )
        .into_any_element()
    }

    fn signed_in(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.devices.is_empty() {
            return None;
        }
        let shown = if self.all { self.devices.len() } else { SHOWN };
        let mut rows: Vec<_> =
            self.devices.iter().take(shown).enumerate().map(|(i, device)| self.device(i, device, theme, cx)).collect();
        let hidden = self.devices.len().saturating_sub(shown);
        if hidden > 0 {
            let more = action("devices-all", "Show all", theme).on_click(cx.listener(|this, _, _, cx| {
                this.all = true;
                cx.notify();
            }));
            rows.push(item(format!("{hidden} more"), None, more, theme));
        }
        let this = cx.entity().downgrade();
        let others = self.devices.iter().any(|device| !device.current).then(|| {
            action("devices-out", "Sign out others", theme)
                .disabled(self.pending)
                .on_click(move |_, _, cx| {
                    let this = this.clone();
                    dialog::confirm(
                        "Sign out your other devices?",
                        "You'll stay signed in here.",
                        "Sign out others",
                        move |_, cx| {
                            let _ = this.update(cx, |this, cx| {
                                this.act(cx, async |api| api.sign_out_other_devices().await.map(drop), |_| ())
                            });
                        },
                        cx,
                    );
                })
                .into_any_element()
        });
        Some(section("Signed in on", others, card(rows, theme)).into_any_element())
    }
}

impl Render for SigningIn {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        div()
            .flex()
            .flex_col()
            .gap_8()
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .when(self.has_password, |el| el.child(self.password(&theme, cx)))
            .children(self.signed_in(&theme, cx))
    }
}
