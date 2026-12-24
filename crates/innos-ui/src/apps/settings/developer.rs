use api::{ApiError, DevToken, NativeApp};
use gpui::{
    AnyElement, AppContext, ClipboardItem, Context, Entity, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window,
    div, prelude::FluentBuilder, px,
};

use super::roles::{Choice, Chooses, describe};
use crate::{
    MONO,
    data::{self, Query},
    dialog,
    errors::error_text,
    format::day,
    parts::problem,
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, checkbox, icon, icon_button},
};

fn hint(text: impl Into<SharedString>, theme: &Theme) -> gpui::Div {
    div()
        .text_size(px(14.))
        .text_color(theme.mist)
        .child(text.into())
}

fn heading(title: &'static str, note: Option<&'static str>, theme: &Theme) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .min_w_0()
        .flex_1()
        .child(
            div()
                .text_size(px(18.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .children(note.map(|n| hint(n, theme)))
}

fn code(text: impl Into<SharedString>, theme: &Theme) -> impl IntoElement {
    div()
        .font_family(MONO)
        .text_color(theme.foreground)
        .child(text.into())
}

fn failure(error: &ApiError) -> SharedString {
    match (&*error.code, &error.detail) {
        ("app_failed", Some(detail)) => format!("That app couldn't be installed: {detail}").into(),
        _ => error_text(error).into(),
    }
}

struct RemoveNative {
    app: NativeApp,
    delete: bool,
    on_remove: std::rc::Rc<dyn Fn(NativeApp, bool, &mut gpui::App)>,
}

impl Render for RemoveNative {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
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
                .on_click(cx.listener(|this, _, _, cx| {
                    let remove = this.on_remove.clone();
                    let (app, delete) = (this.app.clone(), this.delete);
                    dialog::close(cx);
                    remove(app, delete, cx);
                }))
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
    secret: Option<SharedString>,
    copied: bool,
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
            secret: None,
            copied: false,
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
                        this.copied = false;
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

    fn native_section(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let data = self.native.read(cx).data.clone();
        let can_pick = cx.global::<Session>().pick_file.is_some();
        let mut section = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_4()
                    .child(heading(
                        "Native apps",
                        Some("Apps built for innaticalOS, installed from an .inapp file."),
                        theme,
                    ))
                    .when(can_pick, |el| {
                        el.child(
                            button(
                                "install-native",
                                if self.installing {
                                    "Installing…"
                                } else {
                                    "Install from file"
                                },
                                Variant::Outline,
                                Size::Default,
                                theme,
                            )
                            .disabled(self.installing)
                            .when(!self.installing, |el| {
                                el.on_click(cx.listener(|this, _, _, cx| this.install(cx)))
                            }),
                        )
                    }),
            )
            .children(self.native_problem.clone().map(|p| problem(p, theme)));
        match data {
            Some(apps) if !apps.is_empty() => {
                let mut list = div()
                    .flex()
                    .flex_col()
                    .rounded_2xl()
                    .border_1()
                    .border_color(theme.foreground.alpha(0.1));
                for (i, app) in apps.into_iter().enumerate() {
                    let glyph = crate::dock::app_art(&app.name, app.icon.as_deref(), app.icon_style == "glyph", app.hue.as_deref(), 36., theme, cx);
                    let gone = app.clone();
                    let this = cx.entity().downgrade();
                    list = list.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .px_4()
                            .py_3()
                            .when(i > 0, |el| {
                                el.border_t_1().border_color(theme.foreground.alpha(0.1))
                            })
                            .child(glyph)
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .child(
                                        div()
                                            .truncate()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(app.name.clone()),
                                    )
                                    .child(hint(format!("Version {}", app.version), theme)),
                            )
                            .child(if app.builtin {
                                hint("Built in", theme).into_any_element()
                            } else {
                                icon_button(
                                    SharedString::from(format!("remove-native-{}", app.id)),
                                    "trash",
                                    theme,
                                )
                                .disabled(self.installing)
                                .on_click(move |_, _, cx| {
                                    let this = this.clone();
                                    let app = gone.clone();
                                    let view = cx.new(|_| RemoveNative {
                                        app,
                                        delete: false,
                                        on_remove: std::rc::Rc::new(move |app, delete, cx| {
                                            let _ = this.update(cx, |this, cx| {
                                                this.native_work(cx, async move |api| {
                                                    api.remove_native(&app.id, delete)
                                                        .await
                                                        .map(|_| true)
                                                })
                                            });
                                        }),
                                    });
                                    dialog::show(view, cx);
                                })
                                .into_any_element()
                            }),
                    );
                }
                section = section.child(list);
            }
            Some(_) => {
                section = section.child(div().text_color(theme.mist).child("No native apps yet."))
            }
            None => {}
        }
        section.into_any_element()
    }

    fn tokens_section(&mut self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let address = self.address(cx);
        let tokens = self.tokens.read(cx).data.clone().unwrap_or_default();
        let mut section = div().flex().flex_col().gap_3().child(heading(
            "Developer tokens",
            Some("Tokens let the inn command-line tool, CI and scripts use this server. Without a role, a token can deploy and set secrets, and one for the whole cluster can also read logs and install native apps. Tokens can never manage people."),
            theme,
        ));
        if let Some(secret) = self.secret.clone() {
            let copy = secret.clone();
            section = section.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_4()
                    .rounded_2xl()
                    .border_1()
                    .border_color(theme.primary.alpha(0.4))
                    .bg(theme.primary.alpha(0.05))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Copy this token now. It won't be shown again."),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .px_3()
                                    .py_2()
                                    .rounded_xl()
                                    .bg(theme.background.alpha(0.6))
                                    .font_family(MONO)
                                    .text_size(px(14.))
                                    .child(secret),
                            )
                            .child(
                                button("copy-token", "", Variant::Outline, Size::Default, theme)
                                    .child(icon("copy").size(px(14.)).text_color(theme.foreground))
                                    .child(if self.copied { "Copied" } else { "Copy" })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            copy.to_string(),
                                        ));
                                        this.copied = true;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_x_1()
                            .text_size(px(14.))
                            .text_color(theme.mist)
                            .child("Then run")
                            .child(code(format!("inn os sdk login https://{address}"), theme))
                            .child("and paste it when asked."),
                    )
                    .child(
                        div().flex().child(
                            button("token-done", "Done", Variant::Ghost, Size::Default, theme)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.secret = None;
                                    cx.notify();
                                })),
                        ),
                    ),
            );
        } else {
            let ready = !self.name.read(cx).value().trim().is_empty() && !self.pending;
            let selects = self.selects(Some(("", "Deploys, no role")), theme, cx);
            section = section.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(200.))
                            .max_w(px(320.))
                            .child(self.name.clone()),
                    )
                    .child(selects)
                    .child(
                        button(
                            "create-token",
                            "Create token",
                            Variant::Primary,
                            Size::Large,
                            theme,
                        )
                        .disabled(!ready)
                        .when(ready, |el| {
                            el.on_click(cx.listener(|this, _, _, cx| this.create(cx)))
                        }),
                    ),
            );
        }
        section = section.children(self.problem.clone().map(|p| problem(p, theme)));
        if !tokens.is_empty() {
            let mut list = div()
                .flex()
                .flex_col()
                .rounded_2xl()
                .border_1()
                .border_color(theme.foreground.alpha(0.1));
            for (i, token) in tokens.into_iter().enumerate() {
                let used = token
                    .last_used_at
                    .map(|t| format!("Last used {}", day(t)))
                    .unwrap_or_else(|| "Never used".into());
                let revoke = token.clone();
                let reach = match (token.roles.is_empty(), &token.project) {
                    (false, _) => describe(&token.roles),
                    (true, Some(project)) => format!("Deploys {project}"),
                    (true, None) => "Whole cluster".to_owned(),
                };
                list = list.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .px_4()
                        .py_3()
                        .when(i > 0, |el| {
                            el.border_t_1().border_color(theme.foreground.alpha(0.1))
                        })
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .child(
                                    div()
                                        .truncate()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(token.name.clone()),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .gap_x_3()
                                        .text_size(px(14.))
                                        .text_color(theme.mist)
                                        .child(reach)
                                        .child(format!("Made {}", day(token.created_at)))
                                        .child(used),
                                ),
                        )
                        .child(
                            button(
                                SharedString::from(format!("revoke-{}", token.id)),
                                "Revoke",
                                Variant::Outline,
                                Size::Small,
                                theme,
                            )
                            .disabled(self.pending)
                            .when(!self.pending, |el| {
                                el.on_click(cx.listener(move |this, _, _, cx| {
                                    this.revoke(revoke.clone(), cx)
                                }))
                            }),
                        ),
                );
            }
            section = section.child(list);
        }
        section.into_any_element()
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
        let address = self.address(cx);
        let steps = [
            "curl -fsSL https://innatical.cloud/install | sh -s -- --client".to_owned(),
            "inn os sdk setup".into(),
            "inn os sdk new my-app".into(),
            "cd my-app".into(),
            format!("inn os sdk login https://{address}"),
            "inn os sdk push".into(),
        ];
        div()
            .flex()
            .flex_col()
            .gap_10()
            .child(self.native_section(&theme, cx))
            .when(!crate::place::desktop(), |el| el.child(self.tokens_section(&theme, cx)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).child("Build an app"))
                    .child(hint("Install the inn command-line tool, then create and install your first app:", &theme))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .p_4()
                            .rounded_2xl()
                            .bg(theme.foreground.alpha(0.05))
                            .font_family(MONO)
                            .text_size(px(14.))
                            .line_height(px(23.))
                            .overflow_hidden()
                            .children(steps.into_iter().map(|line| div().whitespace_nowrap().child(line))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_x_1()
                            .text_size(px(14.))
                            .text_color(theme.mist)
                            .child("Your app's name, version, icon and widgets go in")
                            .child(code("innapp.toml", &theme))
                            .child("in its folder.")
                            .child(code("inn os sdk push", &theme))
                            .child("builds the app into an .inapp file and installs it here."),
                    ),
            )
    }
}
