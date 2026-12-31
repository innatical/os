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

const PROBLEMS: [(&str, &str); 5] = [
    (
        "join_failed",
        "Couldn't ask Tailscale for a sign-in link. Turn Tailscale off and on again.",
    ),
    (
        "container_failed",
        "Couldn't start Tailscale on the server. Check that Docker is running and /dev/net/tun exists.",
    ),
    (
        "port_in_use",
        "Something else on the server uses port 443, so the control panel can't open at its tailnet name. An entry server uses it for public sites.",
    ),
    (
        "port_denied",
        "innaticalOS isn't allowed to use port 443 on the server.",
    ),
    ("port_failed", "Couldn't open port 443 for the tailnet."),
];

pub struct Tailscale {
    state: Option<Result<State, ApiError>>,
    problem: Option<SharedString>,
    pending: bool,
    keyed: bool,
    panel_keyed: bool,
    key: Entity<TextInput>,
}

impl Tailscale {
    pub fn new(cx: &mut Context<Self>) -> Self {
        crate::sync::on(&["tailscale"], cx, |this, cx| this.refresh(cx));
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
            panel_keyed: false,
            key: cx.new(|cx| TextInput::new(cx).placeholder("tskey-auth-…").secret()),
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
        opens: Option<String>,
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
                        let url = match &opens {
                            Some(service) => state
                                .services
                                .iter()
                                .chain(&state.panel)
                                .find(|named| &named.service == service)
                                .and_then(|named| named.login_url.as_ref()),
                            None => state.login_url.as_ref(),
                        };
                        if let Some(url) = url {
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
        self.run(
            cx,
            async move |api| Ok(Some(api.connect_tailscale(key).await?)),
            None,
        );
    }

    fn add(&mut self, service: String, cx: &mut Context<Self>) {
        let opens = Some(service.clone());
        self.run(
            cx,
            async move |api| Ok(Some(api.add_to_tailnet(&service).await?)),
            opens,
        );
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
                    "Your servers leave your tailnet. Services you added keep their own tailnet names.",
                    "Turn off",
                    move |_, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.run(
                                cx,
                                async move |api| {
                                    api.disconnect_tailscale().await?;
                                    Ok(None)
                                },
                                None,
                            );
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
        Self::row(title, detail, self.stop(theme, cx), theme).into_any_element()
    }

    fn add_panel(&mut self, cx: &mut Context<Self>) {
        let key = Some(self.key.read(cx).value().trim().to_owned()).filter(|k| !k.is_empty());
        if key.is_some() {
            self.key.update(cx, |input, cx| input.set_value("", cx));
        }
        self.panel_keyed = false;
        self.run(
            cx,
            async move |api| Ok(Some(api.add_panel_to_tailnet(key).await?)),
            Some("control_panel".into()),
        );
    }

    fn panel(&self, state: &State, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(panel) = state.panel.clone() else {
            return div().into_any_element();
        };
        let detail = match (panel.state.as_str(), panel.problem.as_deref()) {
            ("off", _) => "Open the control panel at one name that always reaches a server that's running.",
            ("starting", _) => "Joining your tailnet…",
            ("needs_login", _) => "Open Tailscale and approve it to add it to your tailnet.",
            ("ready", _) => "This name keeps working when a server restarts or goes offline.",
            (_, Some("https_off")) => {
                "Turn on HTTPS certificates in your tailnet's DNS settings so it can open."
            }
            (_, Some("needs_approval")) => "An admin needs to approve it in the Tailscale admin console.",
            (_, Some("key_refused")) => "Tailscale didn't accept that key. Remove it and try again.",
            _ => "Couldn't put the control panel on your tailnet. Trying again.",
        };
        let title = match (panel.state.as_str(), panel.host.clone()) {
            ("ready", Some(host)) => div().text_color(theme.primary).child(host),
            (_, Some(host)) => div().child(host),
            _ => div().child("One address for every server"),
        };
        let mut actions = div().flex().gap_2();
        if panel.state == "off" {
            actions = actions
                .child(self.outline("ts-panel-key", "Use an auth key", theme).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.panel_keyed = !this.panel_keyed;
                        cx.notify();
                    },
                )))
                .child(
                    button("ts-panel-add", "Add to tailnet", Variant::Primary, Size::Default, theme)
                        .disabled(self.pending)
                        .on_click(cx.listener(|this, _, _, cx| this.add_panel(cx))),
                );
        } else {
            let this = cx.entity().downgrade();
            actions = actions.child(self.outline("ts-panel-remove", "Remove", theme).on_click(move |_, _, cx| {
                let this = this.clone();
                dialog::confirm(
                    "Remove the control panel's shared name?",
                    "The name stops working. Each server's own name still opens the control panel.",
                    "Remove",
                    move |_, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.run(cx, async move |api| Ok(Some(api.remove_panel_from_tailnet().await?)), None);
                        });
                    },
                    cx,
                );
            }));
        }
        if let Some(url) = panel.login_url.clone().filter(|_| panel.state == "needs_login") {
            actions = actions.child(
                button("ts-panel-open", "Open Tailscale", Variant::Primary, Size::Default, theme)
                    .on_click(move |_, _, cx| cx.open_url(&url)),
            );
        }
        let mut body = div().flex().flex_col().gap_4().child(Self::row(title, detail, actions, theme));
        if self.panel_keyed && panel.state == "off" {
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().child(self.key.clone()))
                    .child(
                        button("ts-panel-join", "Join", Variant::Primary, Size::Default, theme)
                            .disabled(self.pending)
                            .on_click(cx.listener(|this, _, _, cx| this.add_panel(cx))),
                    ),
            );
        }
        section("Control panel", None, body).into_any_element()
    }

    fn services(&self, state: &State, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut list = div().flex().flex_col().gap_3();
        if state.services.is_empty() {
            list =
                list.child(div().text_size(px(14.)).text_color(theme.mist).child(
                    "Services with a web page, and Postgres or MySQL databases, show up here.",
                ));
        }
        for (index, named) in state.services.iter().enumerate() {
            let address = match (&named.host, named.port) {
                (Some(host), Some(port)) => Some(format!("{host}:{port}")),
                (host, _) => host.clone(),
            };
            let detail = match (named.state.as_str(), named.problem.as_deref()) {
                ("off", _) => "Not on your tailnet.",
                ("starting", _) => "Starting its Tailscale device…",
                ("needs_login", _) => "Open Tailscale and approve it to add it to your tailnet.",
                ("ready", _) if named.port.is_some() => {
                    "Connect to this address from any device on your tailnet."
                }
                ("ready", _) => "Open this address from any device on your tailnet.",
                (_, Some("https_off")) => {
                    "Turn on HTTPS certificates in your tailnet's DNS settings so it can open."
                }
                (_, Some("needs_approval")) => {
                    "An admin needs to approve it in the Tailscale admin console."
                }
                (_, Some("service_missing")) => {
                    "This service isn't deployed anymore. Remove it from your tailnet."
                }
                (_, Some("container_failed")) => {
                    "Couldn't start its Tailscale device. Trying again."
                }
                _ => "Couldn't serve it on your tailnet. Trying again.",
            };
            let title = match (named.state.as_str(), address) {
                ("ready", Some(address)) => div().text_color(theme.primary).child(address),
                (_, Some(address)) => div().child(address),
                _ => div().child(named.service.clone()),
            };
            let mut actions = div().flex().gap_2();
            if named.state != "off" {
                actions = actions.child(self.leave(index, named.service.clone(), theme, cx));
            }
            match (named.state.as_str(), named.login_url.clone()) {
                ("off", _) => {
                    let service = named.service.clone();
                    actions = actions.child(
                        button(
                            ("ts-add", index),
                            "Add to tailnet",
                            Variant::Primary,
                            Size::Default,
                            theme,
                        )
                        .disabled(self.pending)
                        .on_click(cx.listener(move |this, _, _, cx| this.add(service.clone(), cx))),
                    );
                }
                ("needs_login", Some(url)) => {
                    actions = actions.child(
                        button(
                            ("ts-approve", index),
                            "Open Tailscale",
                            Variant::Primary,
                            Size::Default,
                            theme,
                        )
                        .on_click(move |_, _, cx| cx.open_url(&url)),
                    );
                }
                _ => {}
            }
            list = list.child(Self::row(title, detail, actions, theme));
        }
        section(
            "Services",
            None,
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .text_size(px(14.))
                        .text_color(theme.mist)
                        .child("Each service you add joins your tailnet as its own device, named after this cluster and the service. Anyone on your tailnet can open it without signing in."),
                )
                .child(list),
        )
        .into_any_element()
    }

    fn leave(
        &self,
        index: usize,
        service: String,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let this = cx.entity().downgrade();
        button(
            ("ts-remove", index),
            "Remove",
            Variant::Ghost,
            Size::Default,
            theme,
        )
        .border_1()
        .border_color(theme.border)
        .disabled(self.pending)
        .on_click(move |_, _, cx| {
            let (this, service) = (this.clone(), service.clone());
            dialog::confirm(
                format!("Remove {service} from your tailnet?"),
                "Its device signs out of Tailscale, and its tailnet name stops working.",
                "Remove",
                move |_, cx| {
                    let service = service.clone();
                    let _ = this.update(cx, |this, cx| {
                        this.run(
                            cx,
                            async move |api| Ok(Some(api.remove_from_tailnet(&service).await?)),
                            None,
                        );
                    });
                },
                cx,
            );
        })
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
                let machine = match (state.on, state.phase.as_str()) {
                    (false, _) => self.off(&theme, cx),
                    (true, "connected") => self.connected(&state, &theme, cx),
                    (true, _) => self.joining(&state, &theme, cx),
                };
                div()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .child(machine)
                    .when(state.panel.is_some(), |el| el.child(self.panel(&state, &theme, cx)))
                    .child(self.services(&state, &theme, cx))
                    .into_any_element()
            }
        };
        page.child(body)
    }
}
