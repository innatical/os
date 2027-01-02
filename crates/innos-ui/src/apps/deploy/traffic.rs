use std::{collections::HashMap, time::Duration};

use api::{Deployment, EntryStatus, TrafficDomain, TrafficEntry};
use gpui::{
    AnyElement, AppContext, ClipboardItem, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, StatefulInteractiveElement, Styled, Task, Window, div,
    prelude::FluentBuilder, px,
};

use super::{
    Go, Route,
    shared::{
        Busy, Done, GREEN, Live, RED, RESTING, Shown, ago, amber_text, code, confirm, dot, fitted, heading, hint, list, red_text,
    },
};
use crate::{
    MONO,
    color::Color,
    dialog,
    format::day,
    parts::problem,
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, icon, icon_button, switch},
};

fn entry_problem(code: &str) -> String {
    match code {
        "port_in_use" => {
            "Something else on this server is using port 80 or 443, like its local address.".into()
        }
        "port_denied" => "innaticalOS isn't allowed to use ports 80 and 443 here.".into(),
        "port_failed" => "Couldn't open ports 80 and 443 on this server.".into(),
        other => other.to_owned(),
    }
}

fn host(address: &str) -> String {
    match address.rsplit_once(':') {
        Some((h, port)) if port.chars().all(|c| c.is_ascii_digit()) => h.to_owned(),
        _ => address.to_owned(),
    }
}

fn column() -> gpui::Div {
    div().flex().flex_none().justify_center().w(px(74.))
}

pub struct TrafficPage {
    live: Entity<Live>,
    go: Go,
    statuses: HashMap<String, EntryStatus>,
    shown: bool,
    token: Entity<TextInput>,
    pending: bool,
    problem: Option<SharedString>,
    _poll: Task<()>,
}

impl Busy for TrafficPage {
    fn busy(&mut self) -> (&mut bool, &mut Option<SharedString>) {
        (&mut self.pending, &mut self.problem)
    }

    fn live(&self) -> Entity<Live> {
        self.live.clone()
    }
}

impl Shown for TrafficPage {
    fn show(&mut self, shown: bool, _: &mut Context<Self>) {
        self.shown = shown;
    }
}

impl TrafficPage {
    pub fn new(live: Entity<Live>, go: Go, cx: &mut Context<Self>) -> Self {
        cx.observe(&live, |_, _, cx| cx.notify()).detach();
        let token = cx.new(|cx| {
            TextInput::new(cx)
                .secret()
                .placeholder("Paste the tunnel token from Cloudflare")
        });
        let this = cx.entity().downgrade();
        token.update(cx, |field, _| {
            field.on_change(move |_, cx| {
                let _ = this.update(cx, |_, cx| cx.notify());
            })
        });
        let poll = cx.spawn(async move |this, cx| {
            loop {
                let Ok((api, entries)) = this.update(cx, |this, cx| {
                    let entries: Vec<String> = this
                        .live
                        .read(cx)
                        .view
                        .as_ref()
                        .map(|v| {
                            v.traffic
                                .entries
                                .iter()
                                .filter(|e| e.entry && e.up)
                                .map(|e| e.id.clone())
                                .collect()
                        })
                        .unwrap_or_default();
                    (cx.global::<Session>().api.clone(), this.shown.then_some(entries))
                }) else {
                    break;
                };
                let Some(entries) = entries else {
                    crate::poll::wait(RESTING, cx).await;
                    continue;
                };
                let results =
                    futures::future::join_all(entries.iter().map(|id| api.entry_status(id))).await;
                let found: HashMap<String, EntryStatus> = entries
                    .into_iter()
                    .zip(results)
                    .filter_map(|(id, r)| r.ok().map(|s| (id, s)))
                    .collect();
                if this
                    .update(cx, |this, cx| {
                        this.statuses = found;
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
                crate::poll::wait(Duration::from_secs(10), cx).await;
            }
        });
        Self {
            live,
            go,
            statuses: HashMap::new(),
            shown: true,
            token,
            pending: false,
            problem: None,
            _poll: poll,
        }
    }

    fn set(
        &mut self,
        entry: &TrafficEntry,
        change: (Option<bool>, Option<bool>, Option<bool>),
        cx: &mut Context<Self>,
    ) {
        let id = entry.id.clone();
        let on = change.0.unwrap_or(entry.entry);
        let ports = change
            .1
            .unwrap_or(if entry.entry { entry.ports } else { true });
        let only = change.2.unwrap_or(entry.only);
        self.act(cx, async move |api| {
            api.set_entry(&id, on, ports, only).await.map(Done::View)
        });
    }

    fn entry_row(
        &self,
        entry: &TrafficEntry,
        view: &Deployment,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let status = self.statuses.get(&entry.id).filter(|_| entry.entry);
        let trouble = match status {
            Some(EntryStatus { problem: Some(code), .. }) => Some((entry_problem(code), red_text(theme))),
            Some(s) if entry.ports && !s.listening => Some(("Opening ports…".to_owned(), theme.mist)),
            Some(s) if view.traffic.tunnel.is_some() && !s.tunnel => Some(("Starting the tunnel…".to_owned(), theme.mist)),
            _ => None,
        };
        let pending = self.pending || !crate::launch::may("traffic", cx);
        let (on, ports, only) = (entry.entry, entry.ports, entry.only);
        let switches = [
            ("entry", on, true, (Some(!on), None, None)),
            ("ports", ports, on, (None, Some(!ports), None)),
            ("only", only, on, (None, None, Some(!only))),
        ];
        let switches: Vec<_> = switches
            .into_iter()
            .map(|(id, on, shown, change)| {
                let entry = entry.clone();
                column().when(shown, |el| {
                    el.child(
                        switch(SharedString::from(format!("{id}-{}", entry.id)), on, pending, theme).when(!pending, |el| {
                            el.on_click(cx.listener(move |this, _, _, cx| {
                                let name = &entry.name;
                                let (title, about, action) = match (id, on) {
                                    ("entry", true) => (
                                        format!("Stop using {name} as an entry?"),
                                        "Domains that point at it stop working.",
                                        "Stop using it",
                                    ),
                                    ("ports", true) => (
                                        format!("Close the ports on {name}?"),
                                        "Domains that point straight at it stop working.",
                                        "Close ports",
                                    ),
                                    ("only", false) => (
                                        format!("Use {name} only as an entry?"),
                                        "Services on it move to the other servers.",
                                        "Entry only",
                                    ),
                                    _ => return this.set(&entry, change, cx),
                                };
                                let (this, entry) = (cx.entity().downgrade(), entry.clone());
                                dialog::confirm(
                                    title,
                                    about,
                                    action,
                                    move |_, cx| {
                                        let _ = this.update(cx, |this, cx| this.set(&entry, change, cx));
                                    },
                                    cx,
                                );
                            }))
                        }),
                    )
                })
            })
            .collect();
        div()
            .px_4()
            .py(px(11.))
            .text_size(px(14.))
            .border_t_1()
            .border_color(theme.foreground.alpha(0.1))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(dot(Color::hex(if entry.up { GREEN } else { RED })))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_x_3()
                            .child(div().truncate().font_weight(FontWeight::MEDIUM).child(entry.name.clone()))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(13.))
                                    .text_color(theme.mist)
                                    .font_family(MONO)
                                    .child(host(&entry.address)),
                            ),
                    )
                    .children(switches),
            )
            .children(trouble.map(|(text, ink)| div().pl_5().pt_1().text_color(ink).child(text)))
            .into_any_element()
    }

    fn certificate(
        &self,
        domain: &TrafficDomain,
        view: &Deployment,
        needed: bool,
    ) -> (String, bool) {
        let issuing = view
            .activity
            .as_ref()
            .and_then(|a| a.issuing.get(domain.host()));
        if let Some(problem) = &domain.problem {
            return (problem.clone(), false);
        }
        if domain.sealed {
            return ("Handled by the service".into(), true);
        }
        if !needed || domain.through.as_deref() == Some("tunnel") {
            return ("Cloudflare".into(), true);
        }
        match issuing.map(|i| i.state.as_str()) {
            Some("issuing") => ("Getting a certificate…".into(), true),
            Some("failed") => (
                issuing
                    .and_then(|i| i.error.clone())
                    .unwrap_or_else(|| "Couldn't get a certificate".into()),
                false,
            ),
            _ => match &domain.certificate {
                Some(cert) if cert.own => (format!("Yours, until {}", day(cert.expires_at)), true),
                Some(_) => (String::new(), true),
                None => ("Waiting for a certificate".into(), true),
            },
        }
    }

    fn domains(&self, view: &Deployment, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let public: Vec<&TrafficEntry> = view
            .traffic
            .entries
            .iter()
            .filter(|e| e.entry && e.ports)
            .collect();
        let needed = !public.is_empty();
        let failed = view.traffic.domains.iter().any(|d| {
            view.activity
                .as_ref()
                .and_then(|a| a.issuing.get(d.host()))
                .is_some_and(|i| i.state == "failed")
        });
        let retry = (failed && crate::launch::may("traffic", cx)).then(|| {
            button(
                "retry-certs",
                "Try again",
                Variant::Outline,
                Size::Small,
                theme,
            )
            .disabled(self.pending)
            .when(!self.pending, |el| {
                el.on_click(cx.listener(|this, _, _, cx| {
                    this.act(cx, async |api| {
                        api.retry_certificates().await?;
                        Ok(Done::Refresh)
                    })
                }))
            })
            .into_any_element()
        });
        let mut section = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading("Domains", retry));
        if view.traffic.domains.is_empty() {
            section = section.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_x_1()
                    .text_size(px(14.))
                    .text_color(theme.mist)
                    .child("None yet. Add")
                    .child(code("domains = [\"app.example.com\"]", theme))
                    .child("to a service."),
            );
        } else {
            let count = view.traffic.domains.len();
            let rows = view.traffic.domains.iter().enumerate().map(|(i, domain)| {
                let (text, fine) = self.certificate(domain, view, needed);
                let notes = div().text_color(theme.mist);
                self.opens(format!("domain-{}", domain.domain), i == 0, i + 1 == count, &domain.service, theme)
                    .child(
                        icon(if fine { "lock" } else { "triangle-exclamation" })
                            .size(px(12.))
                            .flex_none()
                            .text_color(if fine { theme.mist } else { Color::hex(RED) }),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(div().truncate().font_weight(FontWeight::MEDIUM).child(domain.domain.clone()))
                            .when(!fine, |el| el.child(div().text_color(red_text(theme)).child(text.clone())))
                            .when(!domain.rules.is_empty(), |el| el.child(notes.child(domain.rules.join(" \u{b7} ")))),
                    )
                    .when(fine && !text.is_empty(), |el| {
                        el.child(div().flex_none().text_color(theme.mist).child(text))
                    })
                    .when(!domain.service.is_empty(), |el| el.child(self.served(&domain.service, domain.ports.is_empty(), theme)))
            });
            section = section.child(list(theme).text_size(px(14.)).children(rows));
            let by_hand = view.traffic.domains.iter().any(|d| d.through.is_none());
            if !public.is_empty() && by_hand {
                let names = public.iter().map(|e| e.name.as_str()).collect::<Vec<_>>().join(" and ");
                section = section.child(hint(format!("In DNS, point them at the public IP of {names}."), theme));
            }
        }
        section.into_any_element()
    }

    /// A row that opens `service`.
    fn opens(&self, id: String, first: bool, last: bool, service: &str, theme: &Theme) -> gpui::Stateful<gpui::Div> {
        let (go, app, hover) = (self.go.clone(), service.to_owned(), theme.card_hover);
        fitted(div(), first, last)
            .id(SharedString::from(id))
            .flex()
            .items_center()
            .gap_3()
            .px_4()
            .py(px(11.))
            .when(!first, |el| el.border_t_1().border_color(theme.foreground.alpha(0.1)))
            .when(!app.is_empty(), |el| {
                el.cursor_pointer().hover(move |s| s.bg(hover)).on_click(move |_, _, cx| go(Route::Item(app.clone()), cx))
            })
    }

    fn served(&self, service: &str, resting: bool, theme: &Theme) -> gpui::Div {
        let service = service.to_owned();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .text_color(theme.mist)
            .child(if resting { format!("{service} · not running") } else { service })
            .child(icon("chevron-right").size(px(11.)).text_color(theme.mist))
    }

    fn ports(&self, view: &Deployment, theme: &Theme) -> Option<AnyElement> {
        if view.traffic.public.is_empty() {
            return None;
        }
        let open = view.traffic.entries.iter().any(|e| e.entry && e.ports);
        let count = view.traffic.public.len();
        let rows = view.traffic.public.iter().enumerate().map(|(i, port)| {
            let kind = if port.udp { "UDP" } else { "TCP" };
            let text = if port.to == port.port { kind.to_owned() } else { format!("{kind} → {}", port.to) };
            self.opens(format!("public-{}-{kind}", port.port), i == 0, i + 1 == count, &port.service, theme)
                .child(div().font_weight(FontWeight::MEDIUM).child(port.port.to_string()))
                .child(div().flex_1().text_color(theme.mist).child(text))
                .child(self.served(&port.service, false, theme))
        });
        let rows = list(theme).text_size(px(14.)).children(rows);
        Some(
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(heading("Ports", None))
                .when(!open, |el| {
                    el.child(
                        div()
                            .text_size(px(14.))
                            .text_color(amber_text(theme))
                            .child("Closed until an entry server has open ports."),
                    )
                })
                .child(rows)
                .into_any_element(),
        )
    }

    fn tunnel(&self, view: &Deployment, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let service = format!("http://localhost:{}", view.traffic.internal_port);
        let mut section = div().flex().flex_col().gap_3().child(heading("Cloudflare Tunnel", None));
        let manages = crate::launch::may("traffic", cx);
        match &view.traffic.tunnel {
            Some(tunnel) => {
                let this = cx.entity().downgrade();
                let copy = service.clone();
                section = section.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .p_4()
                        .rounded_2xl()
                        .bg(theme.card)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .text_size(px(14.))
                                .child(icon("cloud").size_4().text_color(theme.primary))
                                .child(div().font_weight(FontWeight::MEDIUM).child("Connected"))
                                .child(div().flex_1().min_w_0().truncate().text_color(theme.mist).child(format!("{}, {}", tunnel.by, ago(Some(tunnel.set_at)))))
                                .children(manages.then(|| confirm(
                                    "disconnect-tunnel",
                                    "Disconnect",
                                    "Disconnect the Cloudflare Tunnel?",
                                    "Domains that use it stop working.",
                                    self.pending,
                                    theme,
                                    move |cx| {
                                        let _ = this.update(cx, |this, cx| this.act(cx, async |api| api.remove_tunnel().await.map(Done::View)));
                                    },
                                ))),
                        )
                        .child(hint("Service for each public hostname in Cloudflare:", theme))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(div().min_w_0().flex_1().truncate().px_3().py_2().rounded_xl().bg(theme.foreground.alpha(0.05)).font_family(MONO).text_size(px(14.)).child(service))
                                .child(icon_button("copy-service", "copy", theme).on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.clone())))),
                        ),
                );
            }
            None if !manages => section = section.child(hint("Not connected", theme)),
            None => {
                let ready = !self.token.read(cx).value().trim().is_empty() && !self.pending;
                section = section.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(div().flex_1().min_w(px(256.)).child(self.token.clone()))
                        .child(
                            button(
                                "connect-tunnel",
                                "Connect",
                                Variant::Primary,
                                Size::Large,
                                theme,
                            )
                            .disabled(!ready)
                            .when(ready, |el| {
                                el.on_click(cx.listener(|this, _, _, cx| {
                                    let token = this.token.read(cx).value().trim().to_owned();
                                    this.token.update(cx, |f, cx| f.clear(cx));
                                    this.act(cx, async move |api| {
                                        api.set_tunnel(&token).await.map(Done::View)
                                    });
                                }))
                            }),
                        ),
                );
            }
        }
        section.into_any_element()
    }
}

impl Render for TrafficPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let Some(view) = self.live.read(cx).view.clone() else {
            return div().into_any_element();
        };
        let none = !view.traffic.entries.iter().any(|e| e.entry);
        let mut rows = list(&theme).child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .px_4()
                .py(px(10.))
                .text_size(px(14.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.mist)
                .whitespace_nowrap()
                .child(div().flex_1().child("Server"))
                .children(["Entry", "Open ports", "Entry only"].map(|name| column().child(name))),
        );
        for entry in &view.traffic.entries {
            rows = rows.child(self.entry_row(entry, &view, &theme, cx));
        }
        div()
            .flex()
            .flex_col()
            .gap_8()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(heading("Entry servers", None))
                    .when(none, |el| el.child(div().text_size(px(14.)).text_color(amber_text(&theme)).child("Turn one on so your domains can be reached.")))
                    .child(rows),
            )
            .child(self.domains(&view, &theme, cx))
            .children(self.ports(&view, &theme))
            .child(self.tunnel(&view, &theme, cx))
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .into_any_element()
    }
}
