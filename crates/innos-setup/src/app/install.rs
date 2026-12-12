use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use ui::{
    flow::{card, problem, slider, steps, text_button},
    format::bytes,
    theme::Theme,
    widgets::{Disable, Size, Variant, button, checkbox, icon},
};

use super::{Setup, Source, Step, choice, fetch, progress};
use crate::{
    computer::{self, Computer, EXPERIMENTAL, GIB, Prepared, name},
    job::{Phase, Stopped},
};

const STEPS: [&str; 3] = ["Size", "Review", "Get ready"];
const TITLE: &str = "How much space should it get?";
const RECOVERY_KEY: &str = "https://aka.ms/myrecoverykey";

#[derive(Default)]
pub struct Install {
    computer: Option<Result<Computer, SharedString>>,
    size: Option<u64>,
    has_key: bool,
    busy: bool,
}

impl Setup {
    pub fn resume(&mut self, cx: &mut Context<Self>) {
        let found = cx.background_executor().spawn(async { computer::resume() });
        cx.spawn(async move |this, cx| {
            let found = found.await;
            let _ = this.update(cx, |this, cx| match found {
                Ok(Some(prepared)) if this.step == Step::Home => this.go(Step::Waiting(Box::new(prepared)), cx),
                Ok(_) => {}
                Err(error) => log::warn!("looking for an earlier setup: {error:#}"),
            });
        })
        .detach();
    }

    fn inspect(&mut self, cx: &mut Context<Self>) {
        self.install = Install::default();
        self.problem = None;
        let found = cx.background_executor().spawn(async { computer::inspect() });
        cx.spawn(async move |this, cx| {
            let found = found.await;
            let _ = this.update(cx, |this, cx| {
                match &found {
                    Ok(computer) if computer.arch != this.arch => {
                        this.arch = computer.arch;
                        this.look_up(cx);
                    }
                    Ok(_) => {}
                    Err(error) => log::warn!("looking at this computer: {error:#}"),
                }
                this.install.computer = Some(found.map_err(|e| e.to_string().into()));
                cx.notify();
            });
        })
        .detach();
        self.go(Step::Choose, cx);
    }

    fn picked(&self) -> Option<(&Computer, u64, Source)> {
        let Some(Ok(computer)) = &self.install.computer else { return None };
        let source = self.source()?;
        let space = self.space(computer.space(source.size()).ok()?);
        Some((computer, space, source))
    }

    fn space(&self, (low, high): (u64, u64)) -> u64 {
        self.install.size.unwrap_or_else(|| (low.midpoint(high) / GIB * GIB).min(128 * GIB)).clamp(low, high)
    }

    fn prepare(&mut self, cx: &mut Context<Self>) {
        let Some((computer, space, source)) = self.picked() else { return };
        let computer = computer.clone();
        self.launch(
            Step::Preparing,
            move |job| {
                let size = source.size();
                let (path, _) = fetch(&source, job)?;
                computer::prepare(&path, &source.name(), &computer, space, size, job)
            },
            |this, outcome, _, cx| match outcome {
                Ok(prepared) => this.go(Step::Waiting(Box::new(prepared)), cx),
                Err(error) => {
                    this.problem = (!error.is::<Stopped>()).then(|| error.to_string().into());
                    this.go(Step::Review, cx);
                }
            },
            cx,
        );
    }

    fn act(&mut self, work: impl FnOnce() -> anyhow::Result<()> + Send + 'static, done: Step, cx: &mut Context<Self>) {
        self.install.busy = true;
        self.problem = None;
        let call = cx.background_executor().spawn(async move { work() });
        cx.spawn(async move |this, cx| {
            let result = call.await;
            let _ = this.update(cx, |this, cx| {
                this.install.busy = false;
                match result {
                    Ok(()) => this.go(done, cx),
                    Err(error) => {
                        log::warn!("{error:#}");
                        this.problem = Some(error.to_string().into());
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub fn home_card(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let row = |id, glyph, title: &'static str, detail: SharedString, tag: bool| {
            choice(id, false, false, theme)
                .child(icon(glyph).size(px(22.)).flex_none().text_color(theme.mist))
                .child(words(title, detail, theme))
                .when(tag, |el| el.child(experimental(theme)))
        };
        let body = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                row("setup-here", "laptop", "Install on this computer", format!("No USB stick needed. {} stays, next to it.", name()).into(), EXPERIMENTAL)
                    .on_click(cx.listener(|this, _, _, cx| this.inspect(cx))),
            )
            .child(
                row("setup-usb", "hard-drive", "Make a USB installer", "For another computer, or to try it before installing.".into(), false)
                    .on_click(cx.listener(|this, _, _, cx| this.go(Step::Start, cx))),
            );
        card("Get innatical OS", Some("Where do you want it?".into()), Vec::new(), body.into_any_element(), theme)
    }

    pub fn choose_card(&self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let top = vec![self.back(Step::Home, theme, cx), steps(&STEPS, 0, theme)];
        let mut body = div().flex().flex_col().gap_4();
        let computer = match &self.install.computer {
            None => return card(TITLE, Some("Checking this computer…".into()), top, body.into_any_element(), theme),
            Some(Ok(computer)) => computer,
            Some(Err(error)) => {
                let body = body.child(problem(error.clone(), theme)).child(
                    button("setup-again", "Check again", Variant::Secondary, Size::Default, theme).on_click(cx.listener(|this, _, _, cx| this.inspect(cx))),
                );
                return card(TITLE, None, top, body.into_any_element(), theme);
            }
        };
        if let Some(why) = computer.blocked() {
            let body = body.child(
                button("setup-use-usb", "Make a USB installer", Variant::Primary, Size::Large, theme)
                    .w_full()
                    .on_click(cx.listener(|this, _, _, cx| this.go(Step::Start, cx))),
            );
            return card("This computer needs a USB stick", Some(why.into()), top, body.into_any_element(), theme);
        }
        let Some(source) = self.source() else {
            body = match &self.release {
                Some(Err(error)) => body.child(problem(error.clone(), theme)).child(
                    button("setup-retry", "Try again", Variant::Secondary, Size::Default, theme).on_click(cx.listener(|this, _, _, cx| this.look_up(cx))),
                ),
                _ => body.child(div().text_color(theme.mist).child("Finding the latest version…")),
            };
            let body = body.child(self.file_button(theme, cx));
            return card(TITLE, None, top, body.into_any_element(), theme);
        };
        let range = match computer.space(source.size()) {
            Ok(range) => range,
            Err(why) => {
                let body = body.child(problem(why, theme)).child(
                    button("setup-again", "Check again", Variant::Secondary, Size::Default, theme).on_click(cx.listener(|this, _, _, cx| this.inspect(cx))),
                );
                return card("There isn't enough room yet", None, top, body.into_any_element(), theme);
            }
        };
        let (low, high) = range;
        let size = self.space(range);
        let kept = computer.layout(size, source.size()).and_then(|l| l.system).unwrap_or(computer.system.size);
        let share = |name: &'static str, size: u64| {
            div()
                .flex_1()
                .p_4()
                .rounded(px(16.))
                .bg(theme.raised)
                .child(div().text_size(px(14.)).text_color(theme.mist).child(name))
                .child(div().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD).child(bytes(size as f64)))
        };
        let view = cx.entity().downgrade();
        let body = body
            .child(div().flex().gap_3().child(share("innatical OS", size)).child(share(name(), kept)))
            .when(high > low, |el| {
                let value = (size - low) as f32 / (high - low) as f32;
                el.child(slider("setup-space", value, false, theme, window, cx, move |at, _, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        let size = low + ((high - low) as f64 * f64::from(at)) as u64;
                        this.install.size = Some(if at >= 1. { high } else { size / GIB * GIB });
                        cx.notify();
                    });
                }))
            })
            .child(
                button("setup-review", "Continue", Variant::Primary, Size::Large, theme)
                    .w_full()
                    .on_click(cx.listener(|this, _, _, cx| this.go(Step::Review, cx))),
            )
            .child(div().text_size(px(14.)).text_color(theme.mist).text_center().child(format!("{} · {} to copy", source.name(), bytes(source.size() as f64))))
            .child(self.file_button(theme, cx));
        let subtitle = format!("{} and your files stay. You'll pick which one to start each time.", name());
        card(TITLE, Some(subtitle.into()), top, body.into_any_element(), theme)
    }

    pub fn review_card(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let top = vec![self.back(Step::Choose, theme, cx), steps(&STEPS, 1, theme)];
        let Some((computer, size, source)) = self.picked() else {
            return card("Choose again", Some("Something about this computer changed.".into()), top, div().into_any_element(), theme);
        };
        let line = |glyph: &'static str, text: String| {
            div()
                .flex()
                .gap_3()
                .text_size(px(14.))
                .child(icon(glyph).size(px(14.)).mt(px(3.)).flex_none().text_color(theme.mist))
                .child(div().flex_1().min_w_0().child(text))
        };
        let asks_for_key = computer.bitlocker;
        let kept = computer.layout(size, source.size()).and_then(|l| l.system).unwrap_or(computer.system.size);
        let body = div()
            .flex()
            .flex_col()
            .gap_6()
            .children(self.problem.clone().map(|p| problem(p, theme)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(line("hard-drive", format!("innatical OS gets {}. {} keeps {}.", bytes(size as f64), name(), bytes(kept as f64))))
                    .child(line("triangle-exclamation", "Back up anything important first, like before any change to a disk.".into()))
                    .when(EXPERIMENTAL, |el| {
                        el.child(line(
                            "triangle-exclamation",
                            format!("Installing next to {} is still experimental. If something goes wrong, you may need your backup.", name()),
                        ))
                    })
                    .when(computer.on_battery, |el| el.child(line("triangle-exclamation", "This computer is on battery. Plug it in first.".into())))
                    .when(cfg!(target_os = "linux"), |el| el.child(line("lock", "You'll be asked for your password to make the changes.".into())))
                    .when(asks_for_key, |el| {
                        el.child(line("lock", "This PC uses BitLocker, so Windows may ask for your recovery key the next time it starts.".into()))
                    }),
            )
            .when(asks_for_key, |el| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .text_size(px(14.))
                        .child(
                            div()
                                .id("setup-has-key")
                                .flex()
                                .items_center()
                                .gap_3()
                                .font_weight(FontWeight::MEDIUM)
                                .cursor_pointer()
                                .child(checkbox("setup-has-key-box", self.install.has_key, theme.primary, theme))
                                .child("I have my recovery key")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.install.has_key = !this.install.has_key;
                                    cx.notify();
                                })),
                        )
                        .child(text_button("setup-find-key", "Find it", theme).on_click(|_, _, cx| cx.open_url(RECOVERY_KEY))),
                )
            })
            .child(
                button("setup-prepare", "Get ready", Variant::Primary, Size::Large, theme)
                    .w_full()
                    .disabled(asks_for_key && !self.install.has_key)
                    .when(!asks_for_key || self.install.has_key, |el| el.on_click(cx.listener(|this, _, _, cx| this.prepare(cx)))),
            );
        card(
            format!("Install next to {}", name()),
            Some("You can keep using this computer while it gets ready. It won't restart until you say so.".into()),
            top,
            body.into_any_element(),
            theme,
        )
    }

    pub fn preparing_card(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let title = match self.job.as_ref().map(|j| j.phase()) {
            Some(Phase::Room) => "Making room",
            Some(Phase::Copy) => "Copying the installer",
            _ => "Downloading innatical OS",
        };
        card(
            title,
            Some("You can keep using this computer. If you stop, everything goes back to how it was.".into()),
            vec![steps(&STEPS, 2, theme)],
            progress(self.job.as_deref(), theme, cx),
            theme,
        )
    }

    pub fn waiting_card(&self, prepared: &Prepared, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.install.busy;
        let body = div().flex().flex_col().gap_4().children(self.problem.clone().map(|p| problem(p, theme)));
        let back = prepared.clone();
        if !prepared.ready {
            let body = body.child(
                button("setup-undo", if busy { "Undoing…" } else { "Undo the changes" }, Variant::Primary, Size::Large, theme)
                    .w_full()
                    .disabled(busy)
                    .when(!busy, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            let back = back.clone();
                            this.act(move || computer::undo(&back), Step::Home, cx);
                        }))
                    }),
            );
            return card(
                "Setup didn't finish last time",
                Some(format!("Undo what it changed so {} gets its space back. Then you can start again.", name()).into()),
                Vec::new(),
                body.into_any_element(),
                theme,
            );
        }
        let next = prepared.clone();
        let body = body
            .child(
                button("setup-restart", "Restart now", Variant::Primary, Size::Large, theme).w_full().disabled(busy).when(!busy, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| {
                        let next = next.clone();
                        let done = Step::Waiting(Box::new(next.clone()));
                        this.act(move || computer::start_next(&next).and_then(|()| computer::restart()), done, cx);
                    }))
                }),
            )
            .child(
                text_button("setup-undo", if busy { "One moment…" } else { keep_only() }, theme).disabled(busy).when(!busy, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| {
                        let back = back.clone();
                        this.act(move || computer::undo(&back), Step::Home, cx);
                    }))
                }),
            )
            .child(div().text_size(px(14.)).text_color(theme.mist).child(if cfg!(windows) {
                "If Windows starts again instead, hold Shift while you choose Restart, then pick \"Use a device\" and \"innatical OS setup\".".to_owned()
            } else {
                format!("If {} starts again instead, open the boot menu while the computer starts, often with F12, F8 or Esc, and pick \"innatical OS setup\".", name())
            }));
        card(
            "Ready to install",
            Some(format!("Save your work and close your apps. This computer restarts into the {} installer, which takes about ten minutes.", prepared.version).into()),
            vec![steps(&STEPS, STEPS.len(), theme)],
            body.into_any_element(),
            theme,
        )
    }
}

fn keep_only() -> &'static str {
    static TEXT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    TEXT.get_or_init(|| format!("Undo and keep only {}", name()))
}

fn experimental(theme: &Theme) -> impl IntoElement {
    div()
        .flex_none()
        .px_2()
        .py(px(2.))
        .rounded_full()
        .bg(theme.foreground.alpha(0.08))
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.mist)
        .child("Experimental")
}

fn words(title: &'static str, detail: impl Into<SharedString>, theme: &Theme) -> impl IntoElement {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(div().font_weight(FontWeight::MEDIUM).child(title))
        .child(div().text_size(px(14.)).text_color(theme.mist).child(detail.into()))
}
