use std::{rc::Rc, time::Duration};

use gpui::{
    AnyElement, App, AppContext, Context, Entity, Focusable, FontWeight, IntoElement, ParentElement, Render,
    SharedString, StatefulInteractiveElement, Styled, Task, Window, div, prelude::FluentBuilder, px,
};
use web_time::Instant;

use crate::{
    DISPLAY,
    errors::error_text,
    parts::problem,
    session::{Browser, Session},
    theme::Theme,
    welcome::{card, field, page, text_button},
    widgets::{Size, TextInput, Variant, button},
};

const STUCK_AFTER: Duration = Duration::from_secs(30);

type SignedIn = Rc<dyn Fn(String, &mut Window, &mut App)>;

#[derive(Clone, PartialEq)]
pub enum Start {
    Setup,
    Member { name: String, home: Option<String> },
    Account,
}

#[derive(Clone, PartialEq)]
enum Step {
    Code,
    Choose,
    Cloud,
    Local,
    Join,
    Joined,
    Member { name: String, home: Option<String> },
    Account,
}

pub struct ServerSetup {
    step: Step,
    code: Entity<TextInput>,
    token: Entity<TextInput>,
    username: Entity<TextInput>,
    password: Entity<TextInput>,
    connected: bool,
    pro: bool,
    joined: bool,
    linked: bool,
    pending: bool,
    problem: Option<SharedString>,
    remote: Option<api::Remote>,
    remote_problem: Option<SharedString>,
    address: Option<String>,
    linked_at: Option<Instant>,
    poll: Option<Task<()>>,
    on_signed_in: SignedIn,
    focused: bool,
}

impl ServerSetup {
    pub fn new(
        start: Start,
        pro: bool,
        on_signed_in: impl Fn(String, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let connect = cx.try_global::<Browser>().and_then(|b| b.code.clone());
        let code = cx.new(|cx| TextInput::new(cx).placeholder("XXXX-XXXX-XXXX-XXXX").mono());
        if let Some(value) = &connect {
            code.update(cx, |input, cx| input.set_value(value.clone(), cx));
        }
        let token = cx.new(|cx| TextInput::new(cx).placeholder("INNOS1…").mono());
        let username = cx.new(TextInput::new);
        let password = cx.new(|cx| TextInput::new(cx).secret());
        let this = cx.entity().downgrade();
        for input in [&code, &token, &username, &password] {
            let this = this.clone();
            input.update(cx, |input, _| {
                input.on_submit(move |window, cx| {
                    let _ = this.update(cx, |this, cx| this.submit(window, cx));
                })
            });
        }
        let step = match start {
            Start::Setup => Step::Code,
            Start::Member { name, home } => Step::Member { name, home },
            Start::Account => Step::Account,
        };
        let mut screen = Self {
            step,
            code,
            token,
            username,
            password,
            connected: connect.is_some(),
            pro,
            joined: false,
            linked: false,
            pending: false,
            problem: None,
            remote: None,
            remote_problem: None,
            address: None,
            linked_at: None,
            poll: None,
            on_signed_in: Rc::new(on_signed_in),
            focused: false,
        };
        if let Step::Member { home: Some(home), .. } = &screen.step {
            let current = cx.global::<Session>().api.url("");
            if origin(home) != origin(&current) {
                go(home, cx);
            }
        }
        if screen.step == Step::Code && screen.connected {
            screen.check(window, cx);
        }
        screen
    }

    fn code_value(&self, cx: &App) -> String {
        self.code.read(cx).value().trim().to_owned()
    }

    fn go(&mut self, step: Step, window: &mut Window, cx: &mut Context<Self>) {
        self.problem = None;
        self.focused = false;
        self.poll = None;
        if step == Step::Cloud {
            self.remote = None;
            self.remote_problem = None;
            self.watch(window, cx);
        }
        self.step = step;
        cx.notify();
    }

    fn act<T: 'static>(
        &mut self,
        work: impl Future<Output = api::Result<T>> + 'static,
        done: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pending {
            return;
        }
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.pending = false;
                match result {
                    Ok(value) => done(this, value, window, cx),
                    Err(error) => {
                        this.linked = error.code == "already_linked";
                        this.problem = Some(error_text(&error).into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn check(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (api, code) = (cx.global::<Session>().api.clone(), self.code_value(cx));
        if code.is_empty() {
            return;
        }
        self.act(
            async move { api.check_code(&code).await },
            |this, (), window, cx| this.go(Step::Choose, window, cx),
            window,
            cx,
        );
    }

    fn pair(&mut self, unlink_first: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (api, code) = (cx.global::<Session>().api.clone(), self.code_value(cx));
        self.act(
            async move {
                if unlink_first {
                    api.setup_unlink(&code).await?;
                }
                api.setup_pair(&code).await
            },
            |this, (), window, cx| {
                this.linked = false;
                this.go(Step::Cloud, window, cx);
            },
            window,
            cx,
        );
    }

    fn local(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (api, code) = (cx.global::<Session>().api.clone(), self.code_value(cx));
        self.act(
            async move { api.setup_local(&code).await },
            |this, (), window, cx| this.go(Step::Local, window, cx),
            window,
            cx,
        );
    }

    fn join(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (api, code) = (cx.global::<Session>().api.clone(), self.code_value(cx));
        let token = self.token.read(cx).value().trim().to_owned();
        if token.is_empty() {
            return;
        }
        self.act(
            async move { api.setup_join_cluster(&code, &token).await },
            |this, (), window, cx| {
                this.joined = true;
                this.go(Step::Joined, window, cx);
            },
            window,
            cx,
        );
    }

    fn create_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        let code = self.code_value(cx);
        let username = self.username.read(cx).value().trim().to_owned();
        let password = self.password.read(cx).value().to_owned();
        if code.is_empty() || username.is_empty() || password.is_empty() {
            return;
        }
        self.act(
            async move { api.setup(&code, &username, &password).await },
            |this, token, window, cx| (this.on_signed_in.clone())(token, window, cx),
            window,
            cx,
        );
    }

    fn cloud_action(
        &mut self,
        action: fn(api::Api, String) -> futures::future::LocalBoxFuture<'static, api::Result<()>>,
        back: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (api, code) = (cx.global::<Session>().api.clone(), self.code_value(cx));
        self.act(
            action(api, code),
            move |this, (), window, cx| {
                if back {
                    this.address = None;
                    this.linked_at = None;
                    this.go(Step::Choose, window, cx);
                } else {
                    this.watch(window, cx);
                }
            },
            window,
            cx,
        );
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.step {
            Step::Code => self.check(window, cx),
            Step::Join => self.join(window, cx),
            Step::Account => self.create_account(window, cx),
            _ => {}
        }
    }

    fn watch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (api, code) = (cx.global::<Session>().api.clone(), self.code_value(cx));
        self.poll = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                let result = api.setup_cloud(&code).await;
                let Ok(()) = this.update(cx, |this, cx| {
                    this.seen(result, cx);
                    cx.notify();
                }) else {
                    return;
                };
                crate::poll::wait(Duration::from_secs(2), cx).await;
            }
        }));
    }

    fn seen(&mut self, result: api::Result<api::Remote>, cx: &mut Context<Self>) {
        match result {
            Ok(remote) => {
                if let Some(link) = &remote.link {
                    self.address = Some(link.address.clone());
                    self.linked_at.get_or_insert_with(Instant::now);
                    if remote.tunnel.as_deref() == Some("online") {
                        go(&format!("https://{}", link.address), cx);
                    }
                }
                self.remote = Some(remote);
                self.remote_problem = None;
            }
            Err(error) => match &self.address {
                Some(address) if error.code == "already_set_up" => go(&format!("https://{address}"), cx),
                _ => self.remote_problem = Some(error_text(&error).into()),
            },
        }
    }

    fn focus_first(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.focused {
            return;
        }
        self.focused = true;
        let input = match self.step {
            Step::Code => &self.code,
            Step::Join => &self.token,
            Step::Account if self.code_value(cx).is_empty() => &self.code,
            Step::Account => &self.username,
            _ => return,
        };
        let focus = input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    }

    fn problem_box(&self, theme: &Theme) -> Option<impl IntoElement> {
        self.problem.clone().map(|text| problem(text, theme))
    }

    fn primary(&self, id: &'static str, label: &'static str, theme: &Theme) -> gpui::Stateful<gpui::Div> {
        button(id, label, Variant::Primary, Size::Large, theme)
            .w_full()
            .when(self.pending, |el| el.opacity(0.5).cursor_default())
    }

    fn outline(&self, id: &'static str, label: &'static str, theme: &Theme) -> gpui::Stateful<gpui::Div> {
        button(id, label, Variant::Outline, Size::Large, theme)
            .w_full()
            .when(self.pending, |el| el.opacity(0.5).cursor_default())
    }

    fn code_card(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        card(
            "Set up this server",
            Some("Run sudo inn os setup-code on the server to get your code.".into()),
            Vec::new(),
            div()
                .flex()
                .flex_col()
                .gap_5()
                .children(self.problem_box(theme))
                .child(field("Setup code", self.code.clone(), None))
                .child(
                    self.primary("setup-continue", "Continue", theme)
                        .on_click(cx.listener(|this, _, window, cx| this.check(window, cx))),
                )
                .into_any_element(),
            theme,
        )
    }

    fn choose_card(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let section = |title: &'static str, text: &'static str, action: gpui::Stateful<gpui::Div>, first: bool| {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .when(!first, |el| el.border_t_1().border_color(theme.border).pt_6())
                .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).child(title))
                .child(div().text_size(px(14.)).text_color(theme.mist).child(text))
                .child(div().mt_1().child(action))
        };
        let body = div()
            .flex()
            .flex_col()
            .gap_6()
            .children(self.problem_box(theme))
            .when(self.linked, |el| {
                el.child(
                    self.outline("setup-relink", "Unlink and try again", theme)
                        .on_click(cx.listener(|this, _, window, cx| this.pair(true, window, cx))),
                )
            })
            .child(section(
                "innatical Cloud",
                "Reach it from anywhere at your own address. Sign in with your innatical ID, no password.",
                self.primary("setup-cloud", "Use innatical Cloud", theme)
                    .on_click(cx.listener(|this, _, window, cx| this.pair(false, window, cx))),
                true,
            ))
            .child(section(
                "On your own",
                "Only on your network, with a username and password over HTTPS.",
                self.outline("setup-local", "Set it up on your own", theme)
                    .on_click(cx.listener(|this, _, window, cx| this.local(window, cx))),
                false,
            ))
            .when(self.pro && !self.joined, |el| {
                el.child(section(
                    "Join a cluster",
                    "Link it with servers you already run, using a join token from one of them.",
                    self.outline("setup-join", "Join a cluster", theme)
                        .on_click(cx.listener(|this, _, window, cx| this.go(Step::Join, window, cx))),
                    false,
                ))
            });
        card("How will you reach it?", None, Vec::new(), body.into_any_element(), theme)
    }

    fn cloud_card(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let problem_text = self.problem.clone().or_else(|| self.remote_problem.clone());
        let shown = problem_text.clone().map(|text| problem(text, theme));
        let remote = self.remote.as_ref();
        if let Some(address) = self.address.clone() {
            let intro = if remote.and_then(|r| r.tunnel.as_deref()) == Some("certificate") {
                "Getting your certificate. This can take a few minutes."
            } else {
                "Connecting. You'll be taken to your server."
            };
            let stuck = self.linked_at.is_some_and(|at| at.elapsed() >= STUCK_AFTER);
            let body = div()
                .flex()
                .flex_col()
                .gap_6()
                .child(div().font_weight(FontWeight::MEDIUM).child(address))
                .when(stuck, |el| {
                    el.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .border_t_1()
                            .border_color(theme.border)
                            .pt_6()
                            .children(shown)
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .text_color(theme.mist)
                                    .child("Taking too long? Unlink this server from its innatical account and start over."),
                            )
                            .child(self.outline("setup-unlink", "Unlink and start over", theme).on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.cloud_action(|api, code| Box::pin(async move { api.setup_unlink(&code).await }), true, window, cx)
                                },
                            ))),
                    )
                });
            return card("Almost there", Some(intro.into()), Vec::new(), body.into_any_element(), theme);
        }
        let pairing = remote.and_then(|r| r.pairing.as_ref());
        let cancel = self.outline("setup-cancel", "Cancel", theme).on_click(cx.listener(|this, _, window, cx| {
            this.cloud_action(|api, code| Box::pin(async move { api.setup_cancel(&code).await }), true, window, cx)
        }));
        if let Some(pairing) = pairing.filter(|p| p.status == "approved")
            && let Some(account) = pairing.account.clone()
        {
            let intro = match &pairing.address {
                Some(address) => format!("{} will control this server at {address}.", account.email),
                None => format!("{} will control this server.", account.email),
            };
            let id = account.id.clone();
            let body = div()
                .flex()
                .flex_col()
                .gap_4()
                .children(shown)
                .child(self.primary("setup-confirm", "Yes, that's me", theme).on_click(cx.listener(
                    move |this, _, window, cx| {
                        let (api, code, id) = (cx.global::<Session>().api.clone(), this.code_value(cx), id.clone());
                        this.act(
                            async move { api.setup_confirm(&code, &id).await },
                            |this, (), window, cx| this.watch(window, cx),
                            window,
                            cx,
                        );
                    },
                )))
                .child(cancel);
            return card("Is this you?", Some(intro.into()), Vec::new(), body.into_any_element(), theme);
        }
        if let Some(pairing) = pairing.filter(|p| p.status == "pending") {
            let label = |text: &'static str| div().text_size(px(14.)).text_color(theme.mist).child(text);
            let url = pairing.url.clone();
            let fingerprint = remote.and_then(|r| r.fingerprint.clone()).unwrap_or_default();
            let body = div()
                .flex()
                .flex_col()
                .gap_5()
                .children(shown)
                .child(
                    div()
                        .text_color(theme.mist)
                        .child("Open innatical Cloud and approve this code. Check that the fingerprint matches."),
                )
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
                        .child(div().font_family(crate::MONO).text_size(px(14.)).child(fingerprint)),
                )
                .child(
                    self.primary("setup-open-cloud", "Open innatical Cloud", theme)
                        .on_click(move |_, _, cx| cx.open_url(&url)),
                )
                .child(cancel);
            return card("Link to innatical Cloud", None, Vec::new(), body.into_any_element(), theme);
        }
        let intro = match pairing.map(|p| p.status.as_str()) {
            Some("denied") => Some("The code was refused.".into()),
            Some("expired") => Some("The code expired.".into()),
            _ => None,
        };
        let body = div()
            .flex()
            .flex_col()
            .gap_4()
            .children(shown)
            .child(
                self.primary("setup-get-code", "Get a code", theme)
                    .when(remote.is_none(), |el| el.opacity(0.5).cursor_default())
                    .on_click(cx.listener(|this, _, window, cx| {
                        if this.remote.is_some() {
                            this.cloud_action(|api, code| Box::pin(async move { api.setup_pair(&code).await }), false, window, cx)
                        }
                    })),
            )
            .child(
                self.outline("setup-cloud-back", "Back", theme)
                    .on_click(cx.listener(|this, _, window, cx| this.go(Step::Choose, window, cx))),
            );
        card("Link to innatical Cloud", intro, Vec::new(), body.into_any_element(), theme)
    }

    fn local_card(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let url = cx.global::<Session>().api.url("").replacen("http://", "https://", 1);
        let next = self.primary("setup-https", "Continue", theme).on_click(move |_, _, cx| go(&url, cx));
        if self.connected {
            return card(
                "Continue over HTTPS",
                Some(
                    "inn os connect checked this server's certificate and opened the next step in a new tab. \
                     Your browser will warn you there, because this server made its own certificate."
                        .into(),
                ),
                Vec::new(),
                next.into_any_element(),
                theme,
            );
        }
        let item = |number: &'static str, text: &'static str| {
            div()
                .flex()
                .gap_3()
                .text_color(theme.mist)
                .child(div().flex_none().child(number))
                .child(div().min_w_0().child(text))
        };
        card(
            "Continue over HTTPS",
            Some("Your browser will warn you, because this server made its own certificate.".into()),
            Vec::new(),
            div()
                .flex()
                .flex_col()
                .gap_5()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(item(
                            "1.",
                            "Run sudo inn os fingerprint and compare it with the SHA-256 fingerprint your browser shows.",
                        ))
                        .child(item("2.", "Run sudo inn os setup-code for a new code.")),
                )
                .child(next)
                .into_any_element(),
            theme,
        )
    }

    fn join_card(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        card(
            "Join a cluster",
            Some("Paste the join token from Settings › Servers on a server that's already in the cluster.".into()),
            Vec::new(),
            div()
                .flex()
                .flex_col()
                .gap_5()
                .children(self.problem_box(theme))
                .child(field("Join token", self.token.clone(), None))
                .child(
                    self.primary("setup-join-go", if self.pending { "Joining…" } else { "Join" }, theme)
                        .on_click(cx.listener(|this, _, window, cx| this.join(window, cx))),
                )
                .child(
                    text_button("setup-join-back", "Back", theme)
                        .on_click(cx.listener(|this, _, window, cx| this.go(Step::Choose, window, cx))),
                )
                .into_any_element(),
            theme,
        )
    }

    fn account_card(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        card(
            "Set up this server",
            Some("Run sudo inn os setup-code on the server to get a new code.".into()),
            Vec::new(),
            div()
                .flex()
                .flex_col()
                .gap_5()
                .children(self.problem_box(theme))
                .child(field("Setup code", self.code.clone(), None))
                .child(field(
                    "Username",
                    self.username.clone(),
                    Some(("Lowercase letters, numbers, - and _.", theme.mist)),
                ))
                .child(field("Password", self.password.clone(), Some(("At least 12 characters.", theme.mist))))
                .child(
                    self.primary("setup-account", "Create admin account", theme)
                        .on_click(cx.listener(|this, _, window, cx| this.create_account(window, cx))),
                )
                .into_any_element(),
            theme,
        )
    }
}

impl Render for ServerSetup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        self.focus_first(window, cx);
        let content = match self.step.clone() {
            Step::Code => self.code_card(&theme, cx),
            Step::Choose => self.choose_card(&theme, cx),
            Step::Cloud => self.cloud_card(&theme, cx),
            Step::Local => self.local_card(&theme, cx),
            Step::Join => self.join_card(&theme, cx),
            Step::Joined => card(
                "Joined the cluster",
                Some(
                    "This server is part of the cluster now, and shows up in Settings › Servers on the others. \
                     You can still choose how to reach it."
                        .into(),
                ),
                Vec::new(),
                self.primary("setup-joined", "Choose how to reach it", &theme)
                    .on_click(cx.listener(|this, _, window, cx| this.go(Step::Choose, window, cx)))
                    .into_any_element(),
                &theme,
            ),
            Step::Member { name, home } => {
                let title = format!("Part of {}", if name.is_empty() { "a cluster" } else { &name });
                let intro = if home.is_some() {
                    "This server is managed from its cluster, so there's nothing to set up here."
                } else {
                    "This server is managed from its cluster. Open any server in the cluster to manage it."
                };
                let body = match home {
                    Some(home) => {
                        let label = format!("Open {}", if name.is_empty() { "the cluster" } else { &name });
                        button("setup-member-open", label, Variant::Primary, Size::Large, &theme)
                            .w_full()
                            .on_click(move |_, _, cx| go(&home, cx))
                            .into_any_element()
                    }
                    None => div().into_any_element(),
                };
                card(title, Some(intro.into()), Vec::new(), body, &theme)
            }
            Step::Account => self.account_card(&theme, cx),
        };
        page(content, None, window, cx)
    }
}

fn go(url: &str, cx: &App) {
    match cx.try_global::<Browser>() {
        Some(browser) => (browser.go)(url),
        None => cx.open_url(url),
    }
}

fn origin(url: &str) -> &str {
    let rest = url.split_once("://").map_or(0, |(scheme, _)| scheme.len() + 3);
    match url[rest..].find('/') {
        Some(end) => &url[..rest + end],
        None => url,
    }
}

#[cfg(test)]
mod tests {
    use super::origin;

    #[test]
    fn origins_drop_the_path() {
        assert_eq!(origin("https://a.example:8443/x/y"), "https://a.example:8443");
        assert_eq!(origin("http://10.0.0.2"), "http://10.0.0.2");
    }
}
