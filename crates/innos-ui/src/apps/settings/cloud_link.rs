use std::time::Duration;

use api::{ApiError, Link, Remote};
use gpui::{
    AnyElement, Context, EventEmitter, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, div, px,
};

use crate::{
    DISPLAY, MONO, dialog,
    errors::error_text,
    parts::{pending, problem},
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, Variant, button, switch},
};

use super::Settings;

pub struct Confirmed;

pub struct CloudLink {
    remote: Option<Result<Remote, ApiError>>,
    problem: Option<SharedString>,
    pending: bool,
    set_up_with_cloud: bool,
}

impl CloudLink {
    pub fn new(set_up_with_cloud: bool, cx: &mut Context<Self>) -> Self {
        crate::sync::on(&["remote"], cx, |this, cx| this.refresh(cx));
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let Ok(pairing) = this.update(cx, |this, _| this.pairing()) else {
                    break;
                };
                if pairing {
                    let _ = this.update(cx, |this, cx| this.refresh(cx));
                }
            }
        })
        .detach();
        let mut this = Self {
            remote: None,
            problem: None,
            pending: false,
            set_up_with_cloud,
        };
        this.refresh(cx);
        this
    }

    fn linked_now(&self) -> bool {
        matches!(&self.remote, Some(Ok(remote)) if remote.link.is_some())
    }

    fn seen(&mut self, remote: Result<Remote, ApiError>, cx: &mut Context<Self>) {
        let was = self.linked_now();
        self.remote = Some(remote);
        if !was && self.linked_now() {
            cx.emit(Confirmed);
        }
        cx.notify();
    }

    fn pairing(&self) -> bool {
        matches!(&self.remote, Some(Ok(remote)) if remote.link.is_none()
            && remote.pairing.as_ref().is_some_and(|p| matches!(p.status.as_str(), "pending" | "approved")))
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.pending {
            return;
        }
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let remote = api.remote().await;
            let _ = this.update(cx, |this, cx| {
                if !this.pending {
                    this.seen(remote, cx);
                }
            });
        })
        .detach();
    }

    fn run(
        &mut self,
        cx: &mut Context<Self>,
        action: impl AsyncFnOnce(api::Api) -> Result<(), ApiError> + 'static,
    ) {
        if self.pending {
            return;
        }
        self.pending = true;
        self.problem = None;
        cx.notify();
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let result = action(api.clone()).await;
            let fresh = api.remote().await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                if let Err(error) = result {
                    this.problem = Some(error_text(&error).into());
                }
                this.seen(fresh, cx);
            });
        })
        .detach();
    }

    fn outline(
        &self,
        id: &'static str,
        label: &'static str,
        theme: &Theme,
    ) -> gpui::Stateful<gpui::Div> {
        button(id, label, Variant::Ghost, Size::Default, theme)
            .border_1()
            .border_color(theme.border)
            .disabled(self.pending)
    }

    fn cancel(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        self.outline("cloud-cancel", "Cancel", theme)
            .on_click(cx.listener(|this, _, _, cx| {
                this.run(cx, async move |api| api.cancel_pairing().await.map(drop))
            }))
            .into_any_element()
    }

    fn linked(&self, remote: &Remote, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(link) = remote.link.clone() else {
            return div().into_any_element();
        };
        let since = jiff::Timestamp::from_second(link.linked_at)
            .map(|t| {
                t.to_zoned(jiff::tz::TimeZone::system())
                    .strftime("%b %-d, %Y")
                    .to_string()
            })
            .unwrap_or_default();
        let this = cx.entity().downgrade();
        let thing = thing(remote);
        let unlink = self.outline("cloud-unlink", "Unlink", theme).on_click(move |_, _, cx| {
            let this = this.clone();
            dialog::confirm(
                format!("Unlink {thing}?"),
                "Access from innaticalCloud stops, and people can't sign in here with innaticalID anymore. Accounts and passwords stay.",
                "Unlink",
                move |_, cx| {
                    let _ = this.update(cx, |this, cx| this.run(cx, async move |api| api.unlink().await.map(drop)));
                },
                cx,
            );
        });
        let access = self.access(&link, thing, theme, cx);
        if self.set_up_with_cloud {
            return access;
        }
        div()
            .flex()
            .flex_col()
            .gap_5()
            .child(Settings::row(
                format!("Linked to {}", link.account_email),
                format!("People with an innaticalID can sign in here once they link it. Linked on {since}."),
                unlink,
                theme,
            ))
            .child(access)
            .into_any_element()
    }

    fn access(&self, link: &Link, thing: &'static str, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let on = link.access;
        let instead = if self.set_up_with_cloud {
            "You can still open it at its Tailscale name."
        } else {
            "You can still use your network or Tailscale."
        };
        let warning = format!("{} stops working, along with anything open there now. {instead}", link.address);
        let toggle = switch("cloud-access", on, self.pending, theme).on_click(cx.listener(move |this, _, _, cx| {
            if !on {
                this.run(cx, async |api| api.set_cloud_access(true).await);
                return;
            }
            let this = cx.entity().downgrade();
            dialog::confirm(
                "Turn off access from innaticalCloud?",
                warning.clone(),
                "Turn off",
                move |_, cx| {
                    let _ = this.update(cx, |this, cx| this.run(cx, async |api| api.set_cloud_access(false).await));
                },
                cx,
            );
        }));
        let detail = if on {
            format!("Reach {thing} from anywhere at {}.", link.address)
        } else {
            format!("Lets you reach {thing} from anywhere at {}.", link.address)
        };
        Settings::row("Access from innaticalCloud", detail, toggle, theme).into_any_element()
    }

    fn unlinked(&self, remote: &Remote, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let pairing = remote.pairing.as_ref();
        if let Some(pairing) = pairing.filter(|p| p.status == "approved")
            && let Some(account) = pairing.account.clone()
        {
            let confirm = button(
                "cloud-confirm",
                "Yes, that's me",
                Variant::Primary,
                Size::Default,
                theme,
            )
            .disabled(self.pending)
            .on_click(cx.listener(move |this, _, _, cx| {
                let id = account.id.clone();
                this.run(cx, async move |api| {
                    api.confirm_pairing(&id).await.map(drop)
                })
            }));
            return Settings::row(
                "Is this you?",
                format!("{} will link {} to innaticalCloud.", account.email, thing(remote)),
                div()
                    .flex()
                    .gap_2()
                    .child(self.cancel(theme, cx))
                    .child(confirm),
                theme,
            )
            .into_any_element();
        }
        if let Some(pairing) = pairing.filter(|p| p.status == "pending") {
            let label =
                |text: &'static str| div().text_size(px(14.)).text_color(theme.mist).child(text);
            let url = pairing.url.clone();
            let fingerprint = remote.fingerprint.clone().unwrap_or_default();
            let open = button(
                "cloud-open",
                "Open innaticalCloud",
                Variant::Primary,
                Size::Default,
                theme,
            )
            .on_click(move |_, _, cx| cx.open_url(&url));
            return div()
                .flex()
                .flex_col()
                .gap_5()
                .child(Settings::row(
                    "Link to innaticalCloud",
                    "Open innaticalCloud and approve this code. Check that the fingerprint matches.",
                    div().flex().gap_2().child(self.cancel(theme, cx)).child(open),
                    theme,
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(label("Code"))
                        .child(div().font_family(DISPLAY).text_size(px(36.)).child(pairing.code.clone())),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(label("Fingerprint"))
                        .child(div().font_family(MONO).text_size(px(14.)).child(fingerprint)),
                )
                .into_any_element();
        }
        let detail = match pairing.map(|p| p.status.as_str()) {
            Some("denied") => "The code was refused. Get a new one to try again.",
            Some("expired") => "The code expired. Get a new one to try again.",
            _ if remote.cluster.is_some() => {
                "Links the whole cluster, so people can sign in on every server with their innaticalID. Access from innaticalCloud stays off until you turn it on."
            }
            _ => {
                "Let people sign in here with their innaticalID. Access from innaticalCloud stays off until you turn it on."
            }
        };
        let start = button(
            "cloud-link",
            "Link to innaticalCloud",
            Variant::Primary,
            Size::Default,
            theme,
        )
        .disabled(self.pending)
        .on_click(
            cx.listener(|this, _, _, cx| this.run(cx, async move |api| api.pair().await.map(drop))),
        );
        Settings::row("innaticalCloud", detail, start, theme).into_any_element()
    }
}

fn thing(remote: &Remote) -> &'static str {
    if remote.cluster.is_some() { "this cluster" } else { "this server" }
}

impl EventEmitter<Confirmed> for CloudLink {}

impl Render for CloudLink {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let page = div()
            .flex()
            .flex_col()
            .gap_5()
            .children(self.problem.clone().map(|p| problem(p, &theme)));
        let body = match &self.remote {
            None => pending("cloud-loading", "Checking innaticalCloud…", &theme),
            Some(Err(error)) => problem(error_text(error), &theme).into_any_element(),
            Some(Ok(remote)) if remote.link.is_some() => {
                let remote = remote.clone();
                self.linked(&remote, &theme, cx)
            }
            Some(Ok(remote)) => {
                let remote = remote.clone();
                self.unlinked(&remote, &theme, cx)
            }
        };
        page.child(body)
    }
}
