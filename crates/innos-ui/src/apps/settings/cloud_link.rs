use std::{rc::Rc, time::Duration};

use api::{ApiError, Link, Remote};
use gpui::{
    AnyElement, App, Context, EventEmitter, FontWeight, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, div, px,
};

use super::kit::{action, badge, card, copy, hero, item, line};
use crate::{
    MONO, dialog,
    errors::error_text,
    parts::{pending, problem},
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, Variant, button, switch},
};

pub struct Confirmed;

/// Unlinks a server that was set up with innaticalCloud, which signs the person out.
pub type Leave = Rc<dyn Fn(&mut Window, &mut App)>;

pub struct CloudLink {
    remote: Option<Result<Remote, ApiError>>,
    problem: Option<SharedString>,
    pending: bool,
    leave: Option<Leave>,
}

impl CloudLink {
    pub fn new(leave: Option<Leave>, cx: &mut Context<Self>) -> Self {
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
            leave,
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

    fn cancel(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        button("cloud-cancel", "Cancel", Variant::Outline, Size::Default, theme)
            .disabled(self.pending)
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
        let leave = self.leave.clone();
        let unlink = action("cloud-unlink", "Unlink", theme).disabled(self.pending).on_click(move |_, _, cx| {
            let (this, leave) = (this.clone(), leave.clone());
            let text = if leave.is_some() {
                "You'll lose this page and have to set up the server again on its own network. Your apps keep running."
            } else {
                "Access from innaticalCloud stops, and people can't sign in here with innaticalID anymore. Accounts and passwords stay."
            };
            dialog::confirm(
                format!("Unlink {thing}?"),
                text,
                "Unlink",
                move |window, cx| match &leave {
                    Some(leave) => leave(window, cx),
                    None => {
                        let _ = this.update(cx, |this, cx| this.run(cx, async move |api| api.unlink().await.map(drop)));
                    }
                },
                cx,
            );
        });
        let state = if link.access { "Open from anywhere" } else { "Access is off" };
        let address = copy("cloud-address", "Copy address", format!("https://{}", link.address), theme, cx);
        div()
            .flex()
            .flex_col()
            .gap_8()
            .child(hero(badge("cloud", 64., theme), link.address.clone(), state, theme).child(address))
            .child(card(
                vec![
                    self.access(&link, theme, cx),
                    item("Account", Some(format!("{}, since {since}", link.account_email).into()), unlink, theme),
                ],
                theme,
            ))
            .into_any_element()
    }

    fn access(&self, link: &Link, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let on = link.access;
        let instead = if self.leave.is_some() {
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
        item("Access from innaticalCloud", None, toggle, theme)
    }

    fn unlinked(&self, remote: &Remote, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let pairing = remote.pairing.as_ref();
        if let Some(pairing) = pairing.filter(|p| p.status == "approved")
            && let Some(account) = pairing.account.clone()
        {
            let email = account.email.clone();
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
            return hero(badge("circle-user", 64., theme), "Is this you?", email, theme)
                .child(div().flex().gap_2().child(self.cancel(theme, cx)).child(confirm))
                .into_any_element();
        }
        if let Some(pairing) = pairing.filter(|p| p.status == "pending") {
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
                .gap_8()
                .child(
                    hero(
                        badge("cloud", 64., theme),
                        pairing.code.clone(),
                        "Approve this code in innaticalCloud if the fingerprint matches",
                        theme,
                    )
                    .child(div().flex().gap_2().child(self.cancel(theme, cx)).child(open)),
                )
                .child(card(
                    vec![
                        line()
                            .child(div().flex_none().font_weight(FontWeight::MEDIUM).child("Fingerprint"))
                            .child(div().font_family(MONO).text_size(px(14.)).child(fingerprint))
                            .into_any_element(),
                    ],
                    theme,
                ))
                .into_any_element();
        }
        let ended = match pairing.map(|p| p.status.as_str()) {
            Some("denied") => Some("The code was refused."),
            Some("expired") => Some("The code expired."),
            _ => None,
        };
        let start = button("cloud-link", "Link", Variant::Primary, Size::Default, theme)
            .disabled(self.pending)
            .on_click(cx.listener(|this, _, _, cx| this.run(cx, async move |api| api.pair().await.map(drop))));
        div()
            .flex()
            .flex_col()
            .gap_5()
            .children(ended.map(|text| problem(text, theme)))
            .child(hero(badge("cloud", 64., theme), "innaticalCloud", "Sign in here with an innaticalID", theme).child(start))
            .into_any_element()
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
