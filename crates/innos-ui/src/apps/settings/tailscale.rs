use std::time::Duration;

use api::{ApiError, Tailscale as State};
use gpui::{
    AnyElement, AppContext, Context, Entity, FontWeight, IntoElement, ParentElement, Render,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

use crate::{
    dialog,
    errors::error_text,
    parts::{pending, problem, section},
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button},
};

const PROBLEMS: [(&str, &str); 6] = [
    (
        "not_tagged",
        "This server doesn't have its tag yet. Check that the OAuth client can use the tag, then save it again.",
    ),
    (
        "automation_refused",
        "Tailscale stopped accepting the OAuth client. It may have been deleted.",
    ),
    (
        "container_failed",
        "Couldn't start Tailscale on the server. Check that Docker is running and /dev/net/tun exists.",
    ),
    (
        "port_in_use",
        "Something else on the server uses port 443, so tailnet names can't open. An entry server uses it for public sites.",
    ),
    ("port_denied", "innatical OS isn't allowed to use port 443 on the server."),
    ("port_failed", "Couldn't open port 443 for the tailnet."),
];

pub struct Tailscale {
    state: Option<Result<State, ApiError>>,
    problem: Option<SharedString>,
    pending: bool,
    keyed: bool,
    key: Entity<TextInput>,
    client_id: Entity<TextInput>,
    client_secret: Entity<TextInput>,
    tag: Entity<TextInput>,
}

impl Tailscale {
    pub fn new(cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(5)).await;
                if this.update(cx, |this, cx| this.refresh(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        let mut this = Self {
            state: None,
            problem: None,
            pending: false,
            keyed: false,
            key: cx.new(|cx| TextInput::new(cx).placeholder("tskey-auth-…").secret()),
            client_id: cx.new(|cx| TextInput::new(cx).placeholder("OAuth client ID")),
            client_secret: cx.new(|cx| TextInput::new(cx).placeholder("tskey-client-…").secret()),
            tag: cx.new(|cx| {
                let mut input = TextInput::new(cx).placeholder("tag:innos");
                input.set_value("tag:innos", cx);
                input
            }),
        };
        this.refresh(cx);
        this
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.pending {
            return;
        }
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let state = api.tailscale().await;
            let _ = this.update(cx, |this, cx| {
                if !this.pending {
                    this.state = Some(state);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn run(
        &mut self,
        cx: &mut Context<Self>,
        action: impl AsyncFnOnce(api::Api) -> Result<Option<State>, ApiError> + 'static,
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
            let fresh = api.tailscale().await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match result {
                    Ok(Some(state)) => {
                        if let Some(url) = &state.login_url {
                            cx.open_url(url);
                        }
                        this.state = Some(Ok(state));
                    }
                    Ok(None) => this.state = Some(fresh),
                    Err(error) => this.problem = Some(error_text(&error).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        let key = Some(self.key.read(cx).value().trim().to_owned()).filter(|k| !k.is_empty());
        if key.is_some() {
            self.key.update(cx, |input, cx| input.set_value("", cx));
        }
        self.run(cx, async move |api| {
            Ok(Some(api.connect_tailscale(key).await?))
        });
    }

    fn automate(&mut self, cx: &mut Context<Self>) {
        let id = self.client_id.read(cx).value().trim().to_owned();
        let secret = self.client_secret.read(cx).value().trim().to_owned();
        let tag = self.tag.read(cx).value().trim().to_owned();
        self.client_secret
            .update(cx, |input, cx| input.set_value("", cx));
        self.run(cx, async move |api| {
            Ok(Some(api.automate_tailscale(&id, &secret, &tag).await?))
        });
    }

    fn row(
        title: impl IntoElement,
        detail: impl Into<SharedString>,
        actions: impl IntoElement,
        theme: &Theme,
    ) -> impl IntoElement {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .min_w_0()
                    .child(div().font_weight(FontWeight::MEDIUM).child(title))
                    .child(
                        div()
                            .text_size(px(14.))
                            .text_color(theme.mist)
                            .child(detail.into()),
                    ),
            )
            .child(actions)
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

    fn off(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let detail = "Reach your servers and their services from any device on your tailnet. Traffic goes straight over Tailscale.";
        let sign_in = button(
            "ts-sign-in",
            "Sign in with Tailscale",
            Variant::Primary,
            Size::Default,
            theme,
        )
        .disabled(self.pending)
        .on_click(cx.listener(|this, _, _, cx| this.connect(cx)));
        let keyed = self
            .outline("ts-use-key", "Use an auth key", theme)
            .on_click(cx.listener(|this, _, _, cx| {
                this.keyed = !this.keyed;
                cx.notify();
            }));
        let mut body = div().flex().flex_col().gap_4().child(Self::row(
            "Tailscale",
            detail,
            div().flex().gap_2().child(keyed).child(sign_in),
            theme,
        ));
        if self.keyed {
            let join = button("ts-join", "Join", Variant::Primary, Size::Default, theme)
                .disabled(self.pending)
                .on_click(cx.listener(|this, _, _, cx| this.connect(cx)));
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().child(self.key.clone()))
                    .child(join),
            );
        }
        body.into_any_element()
    }

    fn joining(&self, state: &State, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let (detail, url) = match state.phase.as_str() {
            "needs_login" => match &state.login_url {
                Some(url) => (
                    "Open Tailscale and approve this server to add it to your tailnet.",
                    Some(url.clone()),
                ),
                None => ("Waiting for Tailscale to make a sign-in link…", None),
            },
            "needs_approval" => (
                "An admin needs to approve this server in the Tailscale admin console.",
                None,
            ),
            "stopped" => (
                "Tailscale is stopped on this server. Turn it off and on again.",
                None,
            ),
            _ => ("Starting Tailscale…", None),
        };
        let mut actions = div().flex().gap_2().child(self.stop(theme, cx));
        if let Some(url) = url {
            actions = actions.child(
                button(
                    "ts-open",
                    "Open Tailscale",
                    Variant::Primary,
                    Size::Default,
                    theme,
                )
                .on_click(move |_, _, cx| cx.open_url(&url)),
            );
        }
        Self::row("Tailscale", detail, actions, theme).into_any_element()
    }

    fn stop(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        self.outline("ts-off", "Turn off", theme)
            .on_click(move |_, _, cx| {
                let this = this.clone();
                dialog::confirm(
                    "Turn off Tailscale?",
                    "Your servers leave your tailnet, and their tailnet names stop working.",
                    "Turn off",
                    move |_, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.run(cx, async move |api| {
                                api.disconnect_tailscale().await?;
                                Ok(None)
                            });
                        });
                    },
                    cx,
                );
            })
            .into_any_element()
    }

    fn connected(&self, state: &State, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let name = state.name.clone().unwrap_or_else(|| "Tailscale".into());
        let (title, detail) = if state.https {
            (
                div().text_color(theme.primary).child(name),
                "Open the control panel at this name from any device on your tailnet.",
            )
        } else {
            (
                div().child(name),
                "Turn on HTTPS certificates in your tailnet's DNS settings to open the control panel at this name.",
            )
        };
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(Self::row(title, detail, self.stop(theme, cx), theme))
            .child(self.names(state, theme, cx))
            .into_any_element()
    }

    fn names(&self, state: &State, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if !state.automated {
            let field = |label: &'static str, input: Entity<TextInput>| {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.mist)
                            .child(label),
                    )
                    .child(input)
            };
            let save = button(
                "ts-automate",
                "Name services",
                Variant::Primary,
                Size::Default,
                theme,
            )
            .disabled(self.pending)
            .on_click(cx.listener(|this, _, _, cx| this.automate(cx)));
            return div()
                .flex()
                .flex_col()
                .gap_3()
                .max_w(px(520.))
                .child(Self::row(
                    "Service names",
                    "Give each service its own MagicDNS name, like jellyfin.your-tailnet.ts.net, which anyone on your tailnet can open without signing in. Your other servers also use this OAuth client to join the tailnet. Create one in Tailscale with write access to Services, Devices Core and Auth Keys, and let it use the tag below.",
                    div(),
                    theme,
                ))
                .child(field("Client ID", self.client_id.clone()))
                .child(field("Client secret", self.client_secret.clone()))
                .child(field("Tag", self.tag.clone()))
                .child(div().flex().child(save))
                .into_any_element();
        }
        let stop = self
            .outline("ts-stop-names", "Stop naming", theme)
            .on_click(cx.listener(|this, _, _, cx| {
                this.run(cx, async move |api| {
                    Ok(Some(api.stop_automating_tailscale().await?))
                });
            }));
        let tag = state.tag.clone().unwrap_or_default();
        let mut list = div().flex().flex_col().gap_3();
        if state.services.is_empty() {
            list = list.child(
                div()
                    .text_size(px(14.))
                    .text_color(theme.mist)
                    .child("Services with a web page get a name here within a minute."),
            );
        }
        for named in &state.services {
            let detail = match named.state.as_str() {
                "ready" => "Ready on your tailnet.".to_owned(),
                "approval" => {
                    "Approve this service for this server in the Tailscale admin console."
                        .to_owned()
                }
                "setting" => "Setting up…".to_owned(),
                "taken" => "Another device already uses this name.".to_owned(),
                _ => "Couldn't set up this name. Trying again.".to_owned(),
            };
            let title = named.host.clone().unwrap_or_else(|| named.service.clone());
            let title = div()
                .when(named.state == "ready", |el| el.text_color(theme.primary))
                .child(title);
            list = list.child(Self::row(title, detail, div(), theme));
        }
        section(
            "Service names",
            Some(stop.into_any_element()),
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .text_size(px(14.))
                        .text_color(theme.mist)
                        .child(format!(
                            "Named with {tag} through your OAuth client. If your tailnet has its own access rules, add a grant that lets people reach {tag}."
                        )),
                )
                .child(list),
        )
        .into_any_element()
    }
}

impl Render for Tailscale {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let mut page = div()
            .flex()
            .flex_col()
            .gap_4()
            .children(self.problem.clone().map(|p| problem(p, &theme)));
        let body = match &self.state {
            None => pending("ts-loading", "Checking Tailscale…", &theme),
            Some(Err(error)) => problem(error_text(error), &theme).into_any_element(),
            Some(Ok(state)) => {
                let state = state.clone();
                if let Some(text) = state
                    .problem
                    .as_deref()
                    .and_then(|code| PROBLEMS.iter().find(|(c, _)| *c == code))
                    .map(|(_, text)| *text)
                {
                    page = page.child(problem(text, &theme));
                }
                match (state.on, state.phase.as_str()) {
                    (false, _) => self.off(&theme, cx),
                    (true, "connected") => self.connected(&state, &theme, cx),
                    (true, _) => self.joining(&state, &theme, cx),
                }
            }
        };
        page.child(body)
    }
}
