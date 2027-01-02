use std::time::Duration;

use api::{ApiError, Tailscale as State};
use gpui::{
    AnyElement, AppContext, Context, Entity, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

use super::kit::{AMBER, GREEN, RED, action, badge, card, copy, dot, hero, line, named, nothing};
use crate::{
    color::Color,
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

const HTTPS_OFF: &str = "Turn on HTTPS certificates in your tailnet's DNS settings";

/// How something on the tailnet is doing, as a dot's color and a few words.
fn standing(state: &str, problem: Option<&str>, theme: &Theme) -> (Color, &'static str) {
    match (state, problem) {
        ("off", _) => (theme.foreground.alpha(0.25), "Not on your tailnet"),
        ("starting", _) => (Color::hex(AMBER), "Joining your tailnet…"),
        ("needs_login", _) => (Color::hex(AMBER), "Approve it in Tailscale"),
        ("ready", _) => (Color::hex(GREEN), "Connected"),
        (_, Some("https_off")) => (Color::hex(AMBER), HTTPS_OFF),
        (_, Some("needs_approval")) => (Color::hex(AMBER), "Waiting for a Tailscale admin to approve it"),
        (_, Some("key_refused")) => (Color::hex(RED), "Tailscale didn't accept that key. Remove it and try again"),
        (_, Some("service_missing")) => (Color::hex(RED), "Not deployed anymore"),
        _ => (Color::hex(RED), "Couldn't connect. Trying again"),
    }
}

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

    fn take_key(&mut self, cx: &mut Context<Self>) -> Option<String> {
        let key = Some(self.key.read(cx).value().trim().to_owned()).filter(|k| !k.is_empty());
        if key.is_some() {
            self.key.update(cx, |input, cx| input.set_value("", cx));
        }
        key
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        let key = self.take_key(cx);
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

    fn add_panel(&mut self, cx: &mut Context<Self>) {
        let key = self.take_key(cx);
        self.panel_keyed = false;
        self.run(
            cx,
            async move |api| Ok(Some(api.add_panel_to_tailnet(key).await?)),
            Some("control_panel".into()),
        );
    }

    fn key_entry(
        &self,
        id: &'static str,
        join: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        div().flex().items_center().gap_2().child(div().flex_1().child(self.key.clone())).child(
            button(id, "Join", Variant::Primary, Size::Large, theme)
                .disabled(self.pending)
                .on_click(cx.listener(move |this, _, _, cx| join(this, cx))),
        )
    }

    fn off(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let sign_in = button("ts-sign-in", "Sign in with Tailscale", Variant::Primary, Size::Default, theme)
            .disabled(self.pending)
            .on_click(cx.listener(|this, _, _, cx| this.connect(cx)));
        let keyed = button("ts-use-key", "Use an auth key", Variant::Outline, Size::Default, theme)
            .disabled(self.pending)
            .on_click(cx.listener(|this, _, _, cx| {
                this.keyed = !this.keyed;
                cx.notify();
            }));
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                hero(badge("link", 64., theme), "Tailscale", "Off", theme)
                    .child(div().flex().flex_wrap().gap_2().child(keyed).child(sign_in)),
            )
            .when(self.keyed, |el| el.child(self.key_entry("ts-join", Self::connect, theme, cx)))
            .into_any_element()
    }

    fn joining(&self, state: &State, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let text = match (state.phase.as_str(), &state.login_url) {
            ("needs_login", Some(_)) => "Approve this server in Tailscale",
            ("needs_login", None) => "Getting a sign-in link…",
            ("needs_approval", _) => "Waiting for a Tailscale admin to approve it",
            ("stopped", _) => "Stopped. Turn it off and on again",
            _ => "Starting…",
        };
        let url = state.login_url.clone().filter(|_| state.phase == "needs_login");
        hero(badge("link", 64., theme), "Tailscale", text, theme)
            .child(self.stop(theme, cx))
            .children(url.map(|url| {
                button("ts-open", "Open Tailscale", Variant::Primary, Size::Default, theme)
                    .on_click(move |_, _, cx| cx.open_url(&url))
            }))
            .into_any_element()
    }

    fn stop(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        button("ts-off", "Turn off", Variant::Outline, Size::Default, theme)
            .disabled(self.pending)
            .on_click(move |_, _, cx| {
                let this = this.clone();
                dialog::confirm(
                    "Turn off Tailscale?",
                    "Your servers leave your tailnet. Services you added stay on it.",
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
        let about = match &state.ip {
            _ if !state.https => HTTPS_OFF.to_owned(),
            Some(ip) => format!("Connected, {ip}"),
            None => "Connected".to_owned(),
        };
        hero(badge("link", 64., theme), name.clone(), about, theme)
            .children(state.name.is_some().then(|| copy("ts-copy", "Copy", name, theme, cx)))
            .child(self.stop(theme, cx))
            .into_any_element()
    }

    fn panel(&self, state: &State, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let panel = state.panel.clone()?;
        let off = panel.state == "off";
        let (color, text) = standing(&panel.state, panel.problem.as_deref(), theme);
        let detail = match &panel.host {
            Some(host) if panel.state == "ready" => host.clone(),
            _ => text.to_owned(),
        };
        let mut row = line()
            .child(dot(color))
            .child(named("One address for every server", Some(detail.into()), theme));
        if off {
            row = row
                .child(action("ts-panel-key", "Use an auth key", theme).disabled(self.pending).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.panel_keyed = !this.panel_keyed;
                        cx.notify();
                    },
                )))
                .child(
                    action("ts-panel-add", "Add to tailnet", theme)
                        .disabled(self.pending)
                        .on_click(cx.listener(|this, _, _, cx| this.add_panel(cx))),
                );
        } else {
            if let Some(host) = panel.host.clone().filter(|_| panel.state == "ready") {
                row = row.child(copy("ts-panel-copy", "Copy", host, theme, cx));
            }
            if let Some(url) = panel.login_url.clone().filter(|_| panel.state == "needs_login") {
                row = row.child(
                    action("ts-panel-open", "Open Tailscale", theme).on_click(move |_, _, cx| cx.open_url(&url)),
                );
            }
            let this = cx.entity().downgrade();
            row = row.child(action("ts-panel-remove", "Remove", theme).disabled(self.pending).on_click(
                move |_, _, cx| {
                    let this = this.clone();
                    dialog::confirm(
                        "Remove the shared address?",
                        "Each server's own name still opens the control panel.",
                        "Remove",
                        move |_, cx| {
                            let _ = this.update(cx, |this, cx| {
                                this.run(cx, async move |api| Ok(Some(api.remove_panel_from_tailnet().await?)), None);
                            });
                        },
                        cx,
                    );
                },
            ));
        }
        let mut rows = vec![row.into_any_element()];
        if self.panel_keyed && off {
            rows.push(
                line()
                    .child(self.key_entry("ts-panel-join", Self::add_panel, theme, cx).flex_1())
                    .into_any_element(),
            );
        }
        Some(section("Control panel", None, card(rows, theme)).into_any_element())
    }

    fn services(&self, state: &State, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if state.services.is_empty() {
            return section("Services", None, nothing("cube", "Services you install show up here", theme))
                .into_any_element();
        }
        let mut rows = Vec::new();
        for (index, known) in state.services.iter().enumerate() {
            let ready = known.state == "ready";
            let address = match (&known.host, known.port) {
                (Some(host), Some(port)) => Some(format!("{host}:{port}")),
                (host, _) => host.clone(),
            }
            .filter(|_| ready);
            let (color, text) = standing(&known.state, known.problem.as_deref(), theme);
            let detail = address.clone().unwrap_or_else(|| text.to_owned());
            let mut row =
                line().child(dot(color)).child(named(known.service.clone(), Some(detail.into()), theme).truncate());
            if let Some(address) = address {
                row = row.child(copy(format!("ts-copy-{index}"), "Copy", address, theme, cx));
            }
            if let Some(url) = known.login_url.clone().filter(|_| known.state == "needs_login") {
                row = row.child(
                    action(("ts-approve", index), "Open Tailscale", theme)
                        .on_click(move |_, _, cx| cx.open_url(&url)),
                );
            }
            let service = known.service.clone();
            row = row.child(if known.state == "off" {
                action(("ts-add", index), "Add to tailnet", theme)
                    .disabled(self.pending)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        let (view, service) = (cx.entity().downgrade(), service.clone());
                        dialog::ask(
                            format!("Add {service} to your tailnet?"),
                            "Everyone on your tailnet can open it without signing in.",
                            "Add",
                            Variant::Primary,
                            move |_, cx| {
                                let _ = view.update(cx, |this, cx| this.add(service.clone(), cx));
                            },
                            cx,
                        );
                    }))
                    .into_any_element()
            } else {
                self.leave(index, service, theme, cx)
            });
            rows.push(row.into_any_element());
        }
        section("Services", None, card(rows, theme)).into_any_element()
    }

    fn leave(&self, index: usize, service: String, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        action(("ts-remove", index), "Remove", theme)
            .disabled(self.pending)
            .on_click(move |_, _, cx| {
                let (this, service) = (this.clone(), service.clone());
                dialog::confirm(
                    format!("Remove {service} from your tailnet?"),
                    "Its tailnet address stops working.",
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
        let page = div()
            .flex()
            .flex_col()
            .gap(px(32.))
            .children(self.problem.clone().map(|p| problem(p, &theme)));
        let state = match &self.state {
            None => return page.child(pending("ts-loading", "Checking Tailscale…", &theme)),
            Some(Err(error)) => return page.child(problem(error_text(error), &theme)),
            Some(Ok(state)) => state.clone(),
        };
        let trouble = state
            .problem
            .as_deref()
            .and_then(|code| PROBLEMS.iter().find(|(c, _)| *c == code))
            .map(|(_, text)| problem(*text, &theme));
        let machine = match (state.on, state.phase.as_str()) {
            (false, _) => self.off(&theme, cx),
            (true, "connected") => self.connected(&state, &theme, cx),
            (true, _) => self.joining(&state, &theme, cx),
        };
        page.children(trouble)
            .child(machine)
            .children(self.panel(&state, &theme, cx))
            .child(self.services(&state, &theme, cx))
    }
}
