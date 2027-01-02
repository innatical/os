mod install;

use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::Result;
use futures::channel::oneshot;
use gpui::{
    AnyElement, App, Context, FontWeight, InteractiveElement, IntoElement, ParentElement, PathPromptOptions, Render,
    SharedString, StatefulInteractiveElement, Styled, Task, Window, div, prelude::FluentBuilder, px, relative,
};
use ui::{
    flow::{TypedName, card, page_below, pills, problem, steps, text_button},
    format::bytes,
    theme::Theme,
    widgets::{Disable, Size, Variant, button, icon},
};

use self::install::Install;
use crate::{
    computer::{self, Prepared},
    drives::{self, Drive},
    image::{self, Arch, Release},
    job::{Job, Phase, Stopped},
    update::{self, Update},
    write,
};

const STEPS: [&str; 3] = ["USB", "Review", "Write"];

#[derive(Clone)]
enum Source {
    Release(Release),
    File { path: PathBuf, size: u64 },
}

impl Source {
    fn size(&self) -> u64 {
        match self {
            Self::Release(release) => release.size,
            Self::File { size, .. } => *size,
        }
    }

    fn name(&self) -> String {
        match self {
            Self::Release(release) => format!("innaticalOS {}", release.version),
            Self::File { path, .. } => path.file_name().map_or_else(|| "the image".into(), |n| n.to_string_lossy().into_owned()),
        }
    }
}

enum Updating {
    Ready(Update),
    Installing(Update),
    Failed(Update, SharedString),
}

#[derive(Clone, PartialEq)]
enum Step {
    Home,
    Choose,
    Review,
    Preparing,
    Waiting(Box<Prepared>),
    Start,
    Drive,
    Confirm(Drive),
    Writing(Drive),
    Done,
}

pub struct Setup {
    step: Step,
    arch: Arch,
    install: Install,
    release: Option<Result<Release, SharedString>>,
    file: Option<(PathBuf, u64)>,
    drives: Option<Vec<Drive>>,
    job: Option<Arc<Job>>,
    problem: Option<SharedString>,
    erasing: Option<TypedName>,
    update: Option<Updating>,
    _update: Option<Task<()>>,
    _lookup: Option<Task<()>>,
    _watch: Option<Task<()>>,
    _ticker: Option<Task<()>>,
}

impl Setup {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            step: if computer::SUPPORTED { Step::Home } else { Step::Start },
            install: Install::default(),
            arch: Arch::Pc,
            release: None,
            file: None,
            drives: None,
            job: None,
            problem: None,
            erasing: None,
            update: None,
            _update: None,
            _lookup: None,
            _watch: None,
            _ticker: None,
        };
        this.look_up(cx);
        this.check_for_update(cx);
        if computer::SUPPORTED {
            this.resume(cx);
        }
        this
    }

    fn look_up(&mut self, cx: &mut Context<Self>) {
        self.release = None;
        let arch = self.arch;
        let found = cx.background_executor().spawn(async move { image::latest(arch) });
        self._lookup = Some(cx.spawn(async move |this, cx| {
            let found = found.await;
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = &found {
                    log::warn!("finding the latest release: {error:#}");
                }
                this.release = Some(found.map_err(|e| e.to_string().into()));
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn check_for_update(&mut self, cx: &mut Context<Self>) {
        if update::current().is_none() {
            return;
        }
        let found = cx.background_executor().spawn(async move { update::check() });
        self._update = Some(cx.spawn(async move |this, cx| {
            match found.await {
                Ok(Some(found)) => {
                    let _ = this.update(cx, |this, cx| {
                        this.update = Some(Updating::Ready(found));
                        cx.notify();
                    });
                }
                Ok(None) => {}
                Err(error) => log::warn!("checking for an update: {error:#}"),
            }
        }));
    }

    fn install_update(&mut self, cx: &mut Context<Self>) {
        let Some(Updating::Ready(found) | Updating::Failed(found, _)) = self.update.take() else { return };
        self.update = Some(Updating::Installing(found.clone()));
        let job = found.clone();
        let done = cx.background_executor().spawn(async move { update::install(&job) });
        self._update = Some(cx.spawn(async move |this, cx| {
            let done = done.await;
            let _ = this.update(cx, |this, cx| match done {
                Ok(()) => cx.quit(),
                Err(error) => {
                    log::warn!("updating: {error:#}");
                    this.update = Some(Updating::Failed(found, error.to_string().into()));
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    fn update_banner(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (text, action): (SharedString, Option<AnyElement>) = match self.update.as_ref()? {
            Updating::Ready(found) => (
                format!("Installer {} is out.", found.version).into(),
                Some(
                    button("setup-update", "Update", Variant::Primary, Size::Default, theme)
                        .on_click(cx.listener(|this, _, _, cx| this.install_update(cx)))
                        .into_any_element(),
                ),
            ),
            Updating::Installing(found) => (format!("Updating to Installer {}…", found.version).into(), None),
            Updating::Failed(found, error) => {
                let page = found.page.clone();
                (
                    format!("Couldn't update: {error}").into(),
                    Some(
                        button("setup-update-page", "Download it", Variant::Secondary, Size::Default, theme)
                            .on_click(move |_, _, cx| cx.open_url(&page))
                            .into_any_element(),
                    ),
                )
            }
        };
        Some(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .w_full()
                .max_w(px(560.))
                .px_4()
                .py_3()
                .rounded_xl()
                .bg(theme.raised)
                .child(div().text_sm().child(text))
                .children(action)
                .into_any_element(),
        )
    }

    fn source(&self) -> Option<Source> {
        match (&self.file, &self.release) {
            (Some((path, size)), _) => Some(Source::File { path: path.clone(), size: *size }),
            (None, Some(Ok(release))) => Some(Source::Release(release.clone())),
            _ => None,
        }
    }

    fn go(&mut self, step: Step, cx: &mut Context<Self>) {
        self._watch = (step == Step::Drive).then(|| self.watch(cx));
        self.erasing = match &step {
            Step::Confirm(drive) => Some(TypedName::new(drive.name.clone(), cx)),
            _ => None,
        };
        self.step = step;
        cx.notify();
    }

    fn watch(&mut self, cx: &mut Context<Self>) -> Task<()> {
        self.drives = None;
        cx.spawn(async move |this, cx| {
            loop {
                let found = cx.background_executor().spawn(async { drives::list() }).await;
                let found = match found {
                    Ok(found) => found,
                    Err(error) => {
                        log::warn!("listing drives: {error:#}");
                        Vec::new()
                    }
                };
                if this
                    .update(cx, |this, cx| {
                        if this.drives.as_ref() != Some(&found) {
                            this.drives = Some(found);
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
                cx.background_executor().timer(Duration::from_millis(1500)).await;
            }
        })
    }

    fn pick_file(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Use".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            let _ = this.update(cx, |this, cx| {
                this.file = Some((path, size));
                cx.notify();
            });
        })
        .detach();
    }

    fn start(&mut self, drive: Drive, cx: &mut Context<Self>) {
        let Some(source) = self.source() else { return };
        let target = drive.clone();
        self.launch(
            Step::Writing(drive.clone()),
            move |job| {
                let (path, expect) = fetch(&source, job)?;
                write::write(&path, &target, expect.as_deref(), job)
            },
            move |this, outcome, phase, cx| match outcome {
                Ok(()) => this.go(Step::Done, cx),
                Err(error) => {
                    this.problem = match (error.is::<Stopped>(), phase) {
                        (true, Phase::Download) => None,
                        (true, _) => Some("Stopped partway, so the USB won't start a computer until it's written again.".into()),
                        (false, _) => Some(error.to_string().into()),
                    };
                    this.go(Step::Confirm(drive), cx);
                }
            },
            cx,
        );
    }

    fn launch<T: Send + 'static>(
        &mut self,
        step: Step,
        work: impl FnOnce(&Job) -> Result<T> + Send + 'static,
        after: impl FnOnce(&mut Self, Result<T>, Phase, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let job = Arc::new(Job::default());
        self.job = Some(job.clone());
        self.problem = None;
        self.go(step, cx);
        let (done, result) = oneshot::channel();
        let worker = job.clone();
        std::thread::spawn(move || {
            let _ = done.send(work(&worker));
        });
        self._ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(120)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        }));
        cx.spawn(async move |this, cx| {
            let outcome = result.await.unwrap_or_else(|_| Err(anyhow::anyhow!("It stopped unexpectedly.")));
            if let Err(error) = &outcome {
                log::warn!("{:?}: {error:#}", job.phase());
            }
            let _ = this.update(cx, |this, cx| {
                this._ticker = None;
                this.job = None;
                after(this, outcome, job.phase(), cx);
            });
        })
        .detach();
    }

    fn back(&self, to: Step, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("setup-back")
            .flex()
            .items_center()
            .gap_2()
            .mb(px(-8.))
            .text_size(px(14.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.mist)
            .cursor_pointer()
            .child(icon("arrow-left").size(px(13.)).text_color(theme.mist))
            .child("Back")
            .on_click(cx.listener(move |this, _, _, cx| {
                this.problem = None;
                this.go(to.clone(), cx);
            }))
            .into_any_element()
    }

    fn start_card(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let ready = self.source().is_some();
        let (name, detail, change): (AnyElement, String, AnyElement) = match (&self.file, &self.release) {
            (Some((path, size)), _) => (
                div().truncate().font_weight(FontWeight::MEDIUM).child(Source::File { path: path.clone(), size: *size }.name()).into_any_element(),
                format!("{} · Your image file", bytes(*size as f64)),
                self.file_button(theme, cx),
            ),
            (None, Some(Ok(release))) => (
                div().font_weight(FontWeight::MEDIUM).child(format!("innaticalOS {}", release.version)).into_any_element(),
                format!("{} download", bytes(release.size as f64)),
                self.arch_pills(theme, cx),
            ),
            (None, Some(Err(_))) => (
                div().font_weight(FontWeight::MEDIUM).child("innaticalOS").into_any_element(),
                "Couldn't find the latest version".into(),
                button("setup-retry", "Try again", Variant::Secondary, Size::Small, theme)
                    .on_click(cx.listener(|this, _, _, cx| this.look_up(cx)))
                    .into_any_element(),
            ),
            (None, None) => (
                div().font_weight(FontWeight::MEDIUM).child("innaticalOS").into_any_element(),
                "Finding the latest version…".into(),
                self.arch_pills(theme, cx),
            ),
        };
        let image = choice("setup-image", false, false, theme)
            .child(icon("download").size(px(22.)).text_color(theme.mist))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(name)
                    .child(div().text_size(px(14.)).text_color(theme.mist).child(detail)),
            )
            .child(div().flex_none().child(change));
        let body = div()
            .flex()
            .flex_col()
            .gap_4()
            .child(image)
            .children(match &self.release {
                Some(Err(error)) if self.file.is_none() => Some(problem(error.clone(), theme)),
                _ => None,
            })
            .child(
                button("setup-continue", "Continue", Variant::Primary, Size::Large, theme)
                    .w_full()
                    .disabled(!ready)
                    .when(ready, |el| el.on_click(cx.listener(|this, _, _, cx| this.go(Step::Drive, cx)))),
            )
            .when(self.file.is_none(), |el| el.child(self.file_button(theme, cx)));
        card(
            "Make a USB installer",
            Some("You'll need a USB stick of 8 GB or more. Everything on it will be erased.".into()),
            if computer::SUPPORTED { vec![self.back(Step::Home, theme, cx)] } else { Vec::new() },
            body.into_any_element(),
            theme,
        )
    }

    fn file_button(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if self.file.is_some() {
            return text_button("setup-latest", "Use the latest version", theme)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.file = None;
                    cx.notify();
                }))
                .into_any_element();
        }
        text_button("setup-file", "Use an image file instead", theme)
            .on_click(cx.listener(|this, _, _, cx| this.pick_file(cx)))
            .into_any_element()
    }

    fn arch_pills(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        pills("setup-arch", self.arch, &[(Arch::Pc, "PC"), (Arch::Arm, "ARM")], theme, move |arch, _, cx: &mut App| {
            let _ = this.update(cx, |this, cx| {
                if this.arch != arch {
                    this.arch = arch;
                    this.look_up(cx);
                }
            });
        })
        .into_any_element()
    }

    fn drive_card(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let need = self.source().map_or(0, |s| s.size());
        let mut body = div().flex().flex_col().gap_3();
        match &self.drives {
            None => body = body.child(div().text_color(theme.mist).child("Looking for USB drives…")),
            Some(found) if found.is_empty() => {
                body = body.child(
                    choice("setup-none", false, true, theme)
                        .child(icon("hard-drive").size(px(22.)).text_color(theme.mist))
                        .child(div().text_color(theme.mist).child("Plug in a USB stick. It'll show up here.")),
                )
            }
            Some(found) => {
                for (index, drive) in found.iter().enumerate() {
                    let fits = drive.size >= need;
                    let mut detail = drives::size(drive.size);
                    if !fits {
                        detail.push_str(&format!(" · Too small, needs {}", drives::size(need)));
                    } else if drives::large(drive) {
                        detail.push_str(" · Large, check it's the right one");
                    }
                    let picked = drive.clone();
                    body = body.child(
                        choice(SharedString::from(format!("setup-drive-{index}")), false, !fits, theme)
                            .child(icon("hard-drive").size(px(22.)).text_color(theme.mist))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().truncate().font_weight(FontWeight::MEDIUM).child(drive.name.clone()))
                                    .child(div().text_size(px(14.)).text_color(theme.mist).child(detail)),
                            )
                            .when(fits, |el| {
                                el.on_click(cx.listener(move |this, _, _, cx| this.go(Step::Confirm(picked.clone()), cx)))
                            }),
                    );
                }
            }
        }
        card(
            "Which USB?",
            Some("Pick the drive to turn into an installer.".into()),
            vec![self.back(Step::Start, theme, cx), steps(&STEPS, 0, theme)],
            body.into_any_element(),
            theme,
        )
    }

    fn confirm_card(&mut self, drive: &Drive, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ready = self.erasing.as_ref().is_none_or(|name| name.matches(cx));
        let typed = self.erasing.as_mut().map(|name| name.field(theme, window, cx));
        let source = self.source();
        let what = source.as_ref().map_or_else(|| "innaticalOS".into(), Source::name);
        let mut intro = format!("Everything on this {} drive will be erased, then {what} is written to it.", drives::size(drive.size));
        if matches!(source, Some(Source::Release(_))) {
            intro.push_str(" It downloads first, so it can take a while.");
        }
        let picked = drive.clone();
        let body = div()
            .flex()
            .flex_col()
            .gap_4()
            .children(self.problem.clone().map(|p| problem(p, theme)))
            .when(drives::large(drive), |el| {
                el.child(problem(
                    format!("This is a {} drive, which is big for a USB stick. Make sure it's not a backup drive.", drives::size(drive.size)),
                    theme,
                ))
            })
            .children(typed)
            .child(
                button("setup-write", "Erase and write", Variant::Destructive, Size::Large, theme)
                    .w_full()
                    .disabled(!ready)
                    .when(ready, |el| el.on_click(cx.listener(move |this, _, _, cx| this.start(picked.clone(), cx)))),
            )
            .when(!cfg!(windows), |el| {
                el.child(div().text_size(px(14.)).text_color(theme.mist).text_center().child("You'll be asked for your password to write to the drive."))
            });
        card(format!("Erase {}?", drive.name), Some(intro.into()), vec![self.back(Step::Drive, theme, cx), steps(&STEPS, 1, theme)], body.into_any_element(), theme)
    }

    fn writing_card(&self, drive: &Drive, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let title = match self.job.as_ref().map(|j| j.phase()) {
            Some(Phase::Write) => format!("Writing to {}", drive.name),
            Some(Phase::Verify) => "Checking the USB".to_owned(),
            _ => "Downloading innaticalOS".to_owned(),
        };
        card(
            title,
            Some("Keep the USB plugged in until it's done.".into()),
            vec![steps(&STEPS, 2, theme)],
            progress(self.job.as_deref(), theme, cx),
            theme,
        )
    }

    fn done_card(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let body = div()
            .flex()
            .flex_col()
            .gap_4()
            .child(icon("circle-check").size(px(40.)).text_color(theme.primary))
            .child(
                button("setup-done", "Done", Variant::Primary, Size::Large, theme)
                    .w_full()
                    .on_click(|_, _, cx| cx.quit()),
            )
            .child(text_button("setup-again", "Make another", theme).on_click(cx.listener(|this, _, _, cx| this.go(Step::Drive, cx))));
        card(
            "Your USB is ready",
            Some("Plug it into the computer you want innaticalOS on. Turn it on, open its boot menu (often F12, F11 or Esc right at power-on) and pick the USB.".into()),
            vec![steps(&STEPS, STEPS.len(), theme)],
            body.into_any_element(),
            theme,
        )
    }
}

fn fetch(source: &Source, job: &Job) -> Result<(PathBuf, Option<String>)> {
    match source {
        Source::Release(release) => image::download(release, job).map(|(path, hash)| (path, Some(hash))),
        Source::File { path, .. } => Ok((path.clone(), None)),
    }
}

fn progress(job: Option<&Job>, theme: &Theme, cx: &mut Context<Setup>) -> AnyElement {
    let ((done, total), stopping) = job.map_or(((0, 0), false), |job| (job.progress(), job.stopping()));
    let fraction = if total > 0 { (done as f64 / total as f64).clamp(0., 1.) as f32 } else { 0. };
    let label = if stopping {
        "Stopping…".to_owned()
    } else if total > 0 {
        format!("{} of {}", bytes(done as f64), bytes(total as f64))
    } else {
        "This can take a few minutes…".to_owned()
    };
    div()
        .flex()
        .flex_col()
        .gap_4()
        .child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .h(px(8.))
                        .rounded_full()
                        .overflow_hidden()
                        .bg(theme.raised)
                        .child(div().h_full().w(relative(fraction)).rounded_full().bg(theme.primary)),
                )
                .child(div().text_size(px(14.)).text_color(theme.mist).child(label)),
        )
        .child(text_button("setup-stop", "Stop", theme).disabled(stopping).when(!stopping, |el| {
            el.on_click(cx.listener(|this, _, _, cx| {
                if let Some(job) = &this.job {
                    job.stop();
                }
                cx.notify();
            }))
        }))
        .into_any_element()
}

fn home_story() -> &'static str {
    static STORY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    STORY.get_or_init(|| {
        format!("Install innaticalOS right from here, next to {}. Or put it on a USB stick for another computer.", computer::name())
    })
}

fn choice(id: impl Into<gpui::ElementId>, selected: bool, disabled: bool, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    let hover = theme.foreground.alpha(0.3);
    div()
        .id(id)
        .flex()
        .w_full()
        .items_center()
        .gap_4()
        .p_4()
        .rounded(px(16.))
        .border_1()
        .bg(theme.raised)
        .border_color(if selected { theme.primary } else { theme.raised })
        .when(!selected && !disabled, |el| el.cursor_pointer().hover(move |s| s.border_color(hover)))
        .when(disabled, |el| el.opacity(0.6))
}

impl Render for Setup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let step = self.step.clone();
        let content = match &step {
            Step::Home => self.home_card(&theme, cx),
            Step::Choose => self.choose_card(&theme, window, cx),
            Step::Review => self.review_card(&theme, cx),
            Step::Preparing => self.preparing_card(&theme, cx),
            Step::Waiting(prepared) => self.waiting_card(prepared, &theme, cx),
            Step::Start => self.start_card(&theme, cx),
            Step::Drive => self.drive_card(&theme, cx),
            Step::Confirm(drive) => self.confirm_card(drive, &theme, window, cx),
            Step::Writing(drive) => self.writing_card(drive, &theme, cx),
            Step::Done => self.done_card(&theme, cx),
        };
        let content = match (&step, self.update_banner(&theme, cx)) {
            (Step::Home | Step::Start, Some(banner)) => {
                div().flex().flex_col().items_center().gap_4().child(banner).child(content).into_any_element()
            }
            _ => content,
        };
        let story = match step {
            Step::Home => Some(("Your computer, minus the junk.", home_story())),
            Step::Start => Some((
                "Start with a USB stick.",
                "This downloads the latest innaticalOS and puts it on a USB stick for you. Then start your computer from it to try it out or install it.",
            )),
            _ => None,
        };
        let page = page_below(px(if cfg!(target_os = "macos") { 28. } else { 0. }), content, story, window, cx);
        crate::chrome::wrap(page, &theme, window)
    }
}
