use api::{ApiError, DevToken, NativeApp};
use gpui::{
    AnyElement, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};

use super::{
    kit::{action, card, copy, line, mono, named, nothing, once, quiet},
    roles::{Choice, Chooses, describe},
};
use crate::{
    MONO,
    confirm::TypedName,
    data::{self, Query},
    dialog,
    errors::error_text,
    format::day,
    parts::{problem, section},
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, checkbox, icon_button},
};

fn failure(error: &ApiError) -> SharedString {
    match (&*error.code, &error.detail) {
        ("app_failed", Some(detail)) => format!("That app couldn't be installed: {detail}").into(),
        _ => error_text(error).into(),
    }
}

struct RemoveNative {
    app: NativeApp,
    delete: bool,
    typed: TypedName,
    on_remove: std::rc::Rc<dyn Fn(NativeApp, bool, &mut gpui::App)>,
}

impl Render for RemoveNative {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let ready = !self.delete || self.typed.matches(cx);
        let typed = self.delete.then(|| self.typed.field(&theme, window, cx));
        dialog::card(480., &theme)
            .child(dialog::header(
                format!("Remove {}?", self.app.name),
                "Its data is kept unless you choose to delete it.",
                &theme,
            ))
            .child(
                div()
                    .id("delete-data")
                    .flex()
                    .items_center()
                    .gap_3()
                    .text_size(px(14.))
                    .font_weight(FontWeight::MEDIUM)
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.delete = !this.delete;
                        cx.notify();
                    }))
                    .child(checkbox(
                        "delete-data-box",
                        self.delete,
                        theme.primary,
                        &theme,
                    ))
                    .child("Delete its data too"),
            )
            .children(typed)
            .child(dialog::footer([
                button("cancel", "Cancel", Variant::Outline, Size::Default, &theme)
                    .on_click(|_, _, cx| dialog::close(cx))
                    .into_any_element(),
                button(
                    "remove",
                    "Remove",
                    Variant::Destructive,
                    Size::Default,
                    &theme,
                )
                .disabled(!ready)
                .when(ready, |el| {
                    el.on_click(cx.listener(|this, _, _, cx| {
                        let remove = this.on_remove.clone();
                        let (app, delete) = (this.app.clone(), this.delete);
                        dialog::close(cx);
                        remove(app, delete, cx);
                    }))
                })
                .into_any_element(),
            ]))
    }
}

pub struct Developer {
    native: Entity<Query<data::Native>>,
    tokens: Entity<Query<data::DevTokens>>,
    remote: Entity<Query<data::Remote>>,
    name: Entity<TextInput>,
    choice: Choice,
    adding: bool,
    secret: Option<SharedString>,
    installing: bool,
    native_problem: Option<SharedString>,
    pending: bool,
    problem: Option<SharedString>,
}

impl Developer {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| TextInput::new(cx).placeholder("Name it after your computer"));
        let this = cx.entity().downgrade();
        let change = this.clone();
        name.update(cx, |input, _| {
            input.on_submit(move |_, cx| {
                let _ = this.update(cx, |this, cx| this.create(cx));
            });
            input.on_change(move |_, cx| {
                let _ = change.update(cx, |_, cx| cx.notify());
            });
        });
        data::refresh::<data::Native>(cx);
        if !crate::place::desktop() {
            data::refresh::<data::DevTokens>(cx);
            data::watch::<data::Roles, _>(cx);
            data::watch::<data::Projects, _>(cx);
        }
        Self {
            choice: Choice::new(""),
            native: data::watch::<data::Native, _>(cx),
            tokens: data::watch::<data::DevTokens, _>(cx),
            remote: data::watch::<data::Remote, _>(cx),
            name,
            adding: false,
            secret: None,
            installing: false,
            native_problem: None,
            pending: false,
            problem: None,
        }
    }

    fn address(&self, cx: &gpui::App) -> String {
        self.remote
            .read(cx)
            .data
            .as_ref()
            .and_then(|r| r.link.as_ref())
            .map(|l| l.address.clone())
            .unwrap_or_else(|| cx.global::<Session>().host.to_string())
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_owned();
        if name.is_empty() || self.pending {
            return;
        }
        let api = cx.global::<Session>().api.clone();
        let grant = self.choice.grant();
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = api.create_dev_token_for(&name, &grant).await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match result {
                    Ok(made) => {
                        this.secret = Some(made.secret.into());
                        this.adding = false;
                        this.name.update(cx, |input, cx| input.clear(cx));
                    }
                    Err(error) => this.problem = Some(error_text(&error).into()),
                }
                data::refresh::<data::DevTokens>(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn revoke(&mut self, token: DevToken, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = api.delete_dev_token(&token.id).await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                if let Err(error) = result {
                    this.problem = Some(error_text(&error).into());
                }
                data::refresh::<data::DevTokens>(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn native_work(
        &mut self,
        cx: &mut Context<Self>,
        work: impl AsyncFnOnce(api::Api) -> Result<bool, ApiError> + 'static,
    ) {
        let api = cx.global::<Session>().api.clone();
        self.installing = true;
        self.native_problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = work(api).await;
            let _ = this.update(cx, |this, cx| {
                this.installing = false;
                if let Err(error) = result {
                    this.native_problem = Some(failure(&error));
                }
                data::refresh::<data::Native>(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn install(&mut self, cx: &mut Context<Self>) {
        let Some(pick) = cx.global::<Session>().pick_file.clone() else {
            return;
        };
        self.native_work(cx, async move |api| {
            let Some((_, bytes)) = pick(".inapp", false).await.into_iter().next() else {
                return Ok(false);
            };
            api.install_native(bytes).await.map(|_| true)
        });
    }

    fn ask_remove(&self, app: NativeApp, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let view = cx.new(|cx| RemoveNative {
            typed: TypedName::new(app.name.clone(), cx),
            app,
            delete: false,
            on_remove: std::rc::Rc::new(move |app, delete, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.native_work(cx, async move |api| api.remove_native(&app.id, delete).await.map(|_| true))
                });
            }),
        });
        dialog::show(view, cx);
    }

    fn native_section(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let data = self.native.read(cx).data.clone();
        let install = cx.global::<Session>().pick_file.is_some().then(|| {
            let label = if self.installing { "Installing…" } else { "Install from file" };
            action("install-native", label, theme)
                .disabled(self.installing)
                .when(!self.installing, |el| el.on_click(cx.listener(|this, _, _, cx| this.install(cx))))
                .into_any_element()
        });
        let mut rows = Vec::new();
        for app in data.iter().flatten() {
            let glyph = crate::dock::icon_element(&crate::dock::native_icon(app), 36., theme, cx);
            let gone = app.clone();
            let remove = (!app.builtin).then(|| {
                icon_button(SharedString::from(format!("remove-native-{}", app.id)), "trash", theme)
                    .disabled(self.installing)
                    .on_click(cx.listener(move |this, _, _, cx| this.ask_remove(gone.clone(), cx)))
            });
            let about = if app.builtin { "Built in".to_owned() } else { app.version.clone() };
            rows.push(
                line()
                    .gap_x_3()
                    .child(glyph)
                    .child(named(app.name.clone(), None, theme))
                    .child(quiet(about, theme))
                    .children(remove)
                    .into_any_element(),
            );
        }
        let body = div()
            .flex()
            .flex_col()
            .gap_3()
            .children(self.native_problem.clone().map(|p| problem(p, theme)))
            .children(data.map(|_| {
                if rows.is_empty() {
                    nothing("code", "No native apps yet", theme)
                } else {
                    card(rows, theme)
                }
            }));
        section("Native apps", install, body).into_any_element()
    }

    fn made(&self, secret: SharedString, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let login = format!("inn os sdk login https://{}", self.address(cx));
        let done = button("token-done", "Done", Variant::Outline, Size::Default, theme).on_click(cx.listener(
            |this, _, _, cx| {
                this.secret = None;
                cx.notify();
            },
        ));
        once("copy-token", "Copy this token now. It won't be shown again", secret, theme, cx)
            .child(quiet("Paste it when this command asks for it", theme))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(mono(login.clone(), theme))
                    .child(copy("copy-login", "Copy", login, theme, cx)),
            )
            .child(div().flex().child(done))
    }

    fn form(&mut self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let ready = !self.name.read(cx).value().trim().is_empty() && !self.pending;
        let selects = self.selects(Some(("", "Deploys, no role")), theme, cx);
        let create = button("create-token", "Create", Variant::Primary, Size::Default, theme)
            .disabled(!ready)
            .when(ready, |el| el.on_click(cx.listener(|this, _, _, cx| this.create(cx))));
        line()
            .gap_x_2()
            .child(div().flex_1().min_w(px(200.)).child(self.name.clone()))
            .child(selects)
            .child(create)
            .into_any_element()
    }

    fn tokens_section(&mut self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let tokens = self.tokens.read(cx).data.clone();
        let add = self.secret.is_none().then(|| {
            action("new-token", if self.adding { "Cancel" } else { "New token" }, theme)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.adding = !this.adding;
                    cx.notify();
                }))
                .into_any_element()
        });
        let mut rows = Vec::new();
        if self.adding && self.secret.is_none() {
            rows.push(self.form(theme, cx));
        }
        for token in tokens.iter().flatten() {
            let used = match token.last_used_at {
                Some(at) => format!("Used {}", day(at)),
                None => "Never used".to_owned(),
            };
            let reach = match (token.roles.is_empty(), &token.project) {
                (false, _) => describe(&token.roles),
                (true, Some(project)) => format!("Deploys {project}"),
                (true, None) => "Deploys everything".to_owned(),
            };
            let gone = token.clone();
            let revoke = action(SharedString::from(format!("revoke-{}", token.id)), "Revoke", theme)
                .disabled(self.pending)
                .when(!self.pending, |el| {
                    el.on_click(cx.listener(move |_, _, _, cx| {
                        let (this, token) = (cx.entity().downgrade(), gone.clone());
                        dialog::confirm(
                            format!("Revoke {}?", token.name),
                            "Anything using this token stops working right away.",
                            "Revoke",
                            move |_, cx| {
                                let _ = this.update(cx, |this, cx| this.revoke(token.clone(), cx));
                            },
                            cx,
                        );
                    }))
                });
            rows.push(
                line()
                    .child(named(token.name.clone(), Some(reach.into()), theme))
                    .child(quiet(used, theme))
                    .child(revoke)
                    .into_any_element(),
            );
        }
        let secret = self.secret.clone();
        let body = div()
            .flex()
            .flex_col()
            .gap_3()
            .children(self.problem.clone().map(|p| problem(p, theme)))
            .children(secret.map(|secret| self.made(secret, theme, cx)))
            .children(tokens.map(|_| {
                if rows.is_empty() {
                    nothing("key", "No tokens yet", theme)
                } else {
                    card(rows, theme)
                }
            }));
        section("Developer tokens", add, body).into_any_element()
    }

    fn build_section(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let steps = [
            "curl -fsSL https://innatical.cloud/install | sh -s -- --client".to_owned(),
            "inn os sdk setup".into(),
            "inn os sdk new my-app".into(),
            "cd my-app".into(),
            format!("inn os sdk login https://{}", self.address(cx)),
            "inn os sdk push".into(),
        ];
        let all = copy("copy-steps", "Copy", steps.join("\n"), theme, cx).into_any_element();
        let block = div()
            .flex()
            .flex_col()
            .p_4()
            .rounded(px(16.))
            .bg(theme.card)
            .font_family(MONO)
            .text_size(px(14.))
            .line_height(px(23.))
            .overflow_hidden()
            .children(steps.into_iter().map(|line| div().whitespace_nowrap().child(line)));
        section("Build an app", Some(all), block).into_any_element()
    }
}

impl Chooses for Developer {
    fn choice(&mut self) -> &mut Choice {
        &mut self.choice
    }
}

impl Render for Developer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let tokens = (!crate::place::desktop()).then(|| self.tokens_section(&theme, cx));
        div()
            .flex()
            .flex_col()
            .gap_8()
            .children(tokens)
            .child(self.native_section(&theme, cx))
            .child(self.build_section(&theme, cx))
    }
}
