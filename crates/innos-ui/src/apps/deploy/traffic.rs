use std::{collections::HashMap, time::Duration};

use api::{Deployment, EntryStatus, TrafficDomain, TrafficEntry};
use gpui::{
    AnyElement, AppContext, ClipboardItem, Context, Entity, FontWeight, IntoElement, ParentElement,
    Render, SharedString, StatefulInteractiveElement, Styled, Task, Window, div,
    prelude::FluentBuilder, px,
};

use super::{
    Go, Route,
    shared::{
        Busy, Done, GREEN, Live, RED, RESTING, Shown, ago, amber_text, code, dot, heading, hint, list, red_text,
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
        first: bool,
        view: &Deployment,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let status = self.statuses.get(&entry.id);
        let mut notes: Vec<&str> = Vec::new();
        if entry.entry && entry.ports && status.is_some_and(|s| s.listening) {
            notes.push("Listening on 80 and 443");
        }
        if let Some(status) = status.filter(|_| entry.entry && view.traffic.tunnel.is_some()) {
            notes.push(if status.tunnel {
                "Tunnel connected"
            } else {
                "Tunnel starting"
            });
        }
        if entry.entry && entry.only {
            notes.push("Runs no services");
        }
        let address = if entry.entry && !notes.is_empty() {
            format!("{} · {}", host(&entry.address), notes.join(" · "))
        } else {
            host(&entry.address)
        };
        let (a, b, c) = (entry.clone(), entry.clone(), entry.clone());
        let pending = self.pending || !crate::launch::may("traffic", cx);
        let toggle = |id: &'static str,
                      title: &'static str,
                      detail: &'static str,
                      on: bool,
                      f: Box<dyn Fn(&mut Self, &mut Context<Self>)>,
                      cx: &mut Context<Self>| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_4()
                .child(
                    div()
                        .child(title)
                        .child(div().text_color(theme.mist).child(detail)),
                )
                .child(
                    switch(
                        SharedString::from(format!("{id}-{}", entry.id)),
                        on,
                        pending,
                        theme,
                    )
                    .when(!pending, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| f(this, cx)))
                    }),
                )
        };
        let mut item = div()
            .flex()
            .flex_col()
            .gap_3()
            .px_4()
            .py_3()
            .when(!first, |el| {
                el.border_t_1().border_color(theme.foreground.alpha(0.1))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(dot(Color::hex(if entry.up { GREEN } else { RED })))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .truncate()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(entry.name.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(14.))
                                    .text_color(theme.mist)
                                    .font_family(MONO)
                                    .child(address),
                            ),
                    )
                    .child(
                        switch(
                            SharedString::from(format!("entry-{}", entry.id)),
                            entry.entry,
                            pending,
                            theme,
                        )
                        .when(!pending, |el| {
                            let on = entry.entry;
                            el.on_click(cx.listener(move |this, _, _, cx| {
                                this.set(&a, (Some(!on), None, None), cx)
                            }))
                        }),
                    ),
            );
        if entry.entry {
            let (ports, only) = (entry.ports, entry.only);
            let mut extra = div()
                .ml_5()
                .flex()
                .flex_col()
                .gap_2()
                .text_size(px(14.))
                .child(toggle("ports", "Open ports 80 and 443", "Visitors reach your domains here directly. Turn off if it only runs the Cloudflare Tunnel.", ports, Box::new(move |this, cx| this.set(&b, (None, Some(!ports), None), cx)), cx))
                .child(toggle("only", "Entry only", "Keep services off this server so it only handles traffic.", only, Box::new(move |this, cx| this.set(&c, (None, None, Some(!only)), cx)), cx));
            if let Some(code) = status.and_then(|s| s.problem.clone()) {
                extra = extra.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_color(red_text(theme))
                        .child(
                            icon("triangle-exclamation")
                                .size_3()
                                .text_color(red_text(theme)),
                        )
                        .child(entry_problem(&code)),
                );
            }
            item = item.child(extra);
        }
        item.into_any_element()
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
            return ("Encrypted by the service itself".into(), true);
        }
        if !needed || domain.through.as_deref() == Some("tunnel") {
            return ("Secured by Cloudflare".into(), true);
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
                Some(cert) if cert.own => (
                    format!("Secured until {} with your own certificate", day(cert.expires_at)),
                    true,
                ),
                Some(cert) => (
                    format!("Secured until {}, renews itself", day(cert.expires_at)),
                    true,
                ),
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
                Variant::Ghost,
                Size::Small,
                theme,
            )
            .text_color(theme.mist)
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
                    .child("Give a service a domain with")
                    .child(code("domains = [\"app.example.com\"]", theme))
                    .child("in the deploy file."),
            );
        } else {
            let mut rows = list(theme);
            for (i, domain) in view.traffic.domains.iter().enumerate() {
                let (text, fine) = self.certificate(domain, view, needed);
                let go = self.go.clone();
                let app = domain.service.clone();
                rows = rows.child(
                    super::shared::row(i == 0, theme)
                        .child(
                            icon(if fine { "lock" } else { "triangle-exclamation" })
                                .size(px(13.))
                                .text_color(if fine { theme.mist } else { Color::hex(RED) }),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .child(
                                    div()
                                        .truncate()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(domain.domain.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(14.))
                                        .text_color(if fine { theme.mist } else { red_text(theme) })
                                        .child(text),
                                )
                                .when(!domain.rules.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .text_size(px(14.))
                                            .text_color(theme.mist)
                                            .child(domain.rules.join(" \u{b7} ")),
                                    )
                                }),
                        )
                        .children((!domain.service.is_empty()).then(|| {
                            button(
                                SharedString::from(format!("domain-{}", domain.domain)),
                                format!(
                                    "{}{}",
                                    domain.service,
                                    if domain.ports.is_empty() {
                                        " (not running yet)"
                                    } else {
                                        ""
                                    }
                                ),
                                Variant::Ghost,
                                Size::Small,
                                theme,
                            )
                            .text_color(theme.mist)
                            .on_click(move |_, _, cx| go(Route::Item(app.clone()), cx))
                        })),
                );
            }
            section = section.child(rows);
            let by_hand = view.traffic.domains.iter().any(|d| d.through.is_none());
            if !public.is_empty() && by_hand {
                let targets = public
                    .iter()
                    .map(|e| format!("{} ({})", host(&e.address), e.name))
                    .collect::<Vec<_>>()
                    .join(", ");
                section = section.child(hint(
                    format!(
                        "Point each domain at {} public IP with an A record, or an AAAA record for IPv6: {targets}. List more than one so visitors still get through if one goes down.",
                        if public.len() == 1 { "this entry's" } else { "these entries'" }
                    ),
                    theme,
                ));
            }
        }
        section.into_any_element()
    }

    fn ports(&self, view: &Deployment, theme: &Theme) -> Option<AnyElement> {
        if view.traffic.public.is_empty() {
            return None;
        }
        let open = view.traffic.entries.iter().any(|e| e.entry && e.ports);
        let mut rows = list(theme);
        for (i, port) in view.traffic.public.iter().enumerate() {
            let go = self.go.clone();
            let app = port.service.clone();
            let kind = if port.udp { "UDP" } else { "TCP" };
            let text = if port.to == port.port {
                kind.to_owned()
            } else {
                format!("{kind} to port {} of the service", port.to)
            };
            rows = rows.child(
                super::shared::row(i == 0, theme)
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(div().font_weight(FontWeight::MEDIUM).child(port.port.to_string()))
                            .child(div().text_size(px(14.)).text_color(theme.mist).child(text)),
                    )
                    .child(
                        button(
                            SharedString::from(format!("public-{}-{kind}", port.port)),
                            port.service.clone(),
                            Variant::Ghost,
                            Size::Small,
                            theme,
                        )
                        .text_color(theme.mist)
                        .on_click(move |_, _, cx| go(Route::Item(app.clone()), cx)),
                    ),
            );
        }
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
                            .child("They open once an entry server has open ports."),
                    )
                })
                .child(rows)
                .into_any_element(),
        )
    }

    fn tunnel(&self, view: &Deployment, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let entries: Vec<String> = view
            .traffic
            .entries
            .iter()
            .filter(|e| e.entry)
            .map(|e| e.name.clone())
            .collect();
        let service = format!("http://localhost:{}", view.traffic.internal_port);
        let mut section = div().flex().flex_col().gap_3().child(heading("Cloudflare Tunnel", None)).child(hint(
            "Reach your domains through Cloudflare without opening any ports. Every entry server runs a connector, so the tunnel stays up if one goes down.",
            theme,
        ));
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
                        .border_1()
                        .border_color(theme.foreground.alpha(0.1))
                        .child(div().flex().items_center().gap_2().font_weight(FontWeight::MEDIUM).child(icon("cloud").size_4().text_color(theme.primary)).child("Connected").child(div().font_weight(FontWeight::NORMAL).text_color(theme.mist).child(format!("by {} {}", tunnel.by, ago(Some(tunnel.set_at))))))
                        .child(hint(
                            format!(
                                "{} In Cloudflare, add a public hostname for each domain with this service:",
                                if entries.is_empty() { "Turn on an entry server above so the connector has somewhere to run.".to_owned() } else { format!("Running on {}.", entries.join(", ")) }
                            ),
                            theme,
                        ))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(div().min_w_0().flex_1().truncate().px_3().py_2().rounded_xl().bg(theme.foreground.alpha(0.05)).font_family(MONO).text_size(px(14.)).child(service))
                                .child(icon_button("copy-service", "copy", theme).on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.clone())))),
                        )
                        .when(manages,|el| el.child(div().flex().child(dialog::confirm_button(
                            "disconnect-tunnel",
                            "Disconnect",
                            "Disconnect the Cloudflare Tunnel?",
                            "The connectors stop, so your domains stop working through Cloudflare until you connect again.",
                            self.pending,
                            theme,
                            move |cx| {
                                let _ = this.update(cx, |this, cx| this.act(cx, async |api| api.remove_tunnel().await.map(Done::View)));
                            },
                        )))),
                );
            }
            None if !manages => section = section.child(hint("It isn't connected.", theme)),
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
        let mut rows = list(&theme);
        for (i, entry) in view.traffic.entries.iter().enumerate() {
            rows = rows.child(self.entry_row(entry, i == 0, &view, &theme, cx));
        }
        div()
            .flex()
            .flex_col()
            .gap_8()
            .child(hint("Entry servers take visitors for your domains and spread them across healthy copies of each service, wherever they run.", &theme))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(heading("Entry servers", None))
                    .when(none, |el| el.child(div().text_size(px(14.)).text_color(amber_text(&theme)).child("Turn on at least one entry so your domains can be reached.")))
                    .child(rows),
            )
            .child(self.domains(&view, &theme, cx))
            .children(self.ports(&view, &theme))
            .child(self.tunnel(&view, &theme, cx))
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .into_any_element()
    }
}
