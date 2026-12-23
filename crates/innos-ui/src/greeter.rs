use std::rc::Rc;

use api::DesktopPerson;
use gpui::{
    AnimationExt, App, AppContext, Context, Entity, Focusable, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window,
    div, prelude::FluentBuilder, px,
};

use crate::{
    DISPLAY,
    backdrop::{backdrop, wordmark},
    errors::error_text,
    motion,
    session::Session,
    theme::Theme,
    widgets::{Size, TextInput, Variant, button, icon},
};

type SignedIn = Rc<dyn Fn(String, &mut Window, &mut App)>;

pub struct Greeter {
    people: Vec<DesktopPerson>,
    chosen: Option<usize>,
    password: Entity<TextInput>,
    pending: bool,
    problem: Option<SharedString>,
    on_signed_in: SignedIn,
    focus_password: bool,
    windows: bool,
}

impl Greeter {
    pub fn new(
        people: Vec<DesktopPerson>,
        on_signed_in: impl Fn(String, &mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        let password = cx.new(|cx| TextInput::new(cx).secret().placeholder("Password"));
        let this = cx.entity().downgrade();
        password.update(cx, |input, _| {
            let submit = this.clone();
            input.on_submit(move |window, cx| {
                let _ = submit.update(cx, |this, cx| this.submit(window, cx));
            });
            let back = this.clone();
            input.on_cancel(move |_, cx| {
                let _ = back.update(cx, |this, cx| this.back(cx));
            });
        });
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let found = api.has_windows().await.unwrap_or(false);
            let _ = this.update(cx, |this, cx| {
                this.windows = found;
                cx.notify();
            });
        })
        .detach();
        let chosen = (people.len() == 1).then_some(0);
        crate::prefs::preview_person(chosen.and_then(|i| people[i].look.as_ref()), cx);
        Self {
            people,
            chosen,
            password,
            pending: false,
            problem: None,
            on_signed_in: Rc::new(on_signed_in),
            focus_password: chosen.is_some(),
            windows: false,
        }
    }

    fn power(&self, theme: &Theme) -> gpui::Div {
        let mut actions = vec![("Restart", "restart"), ("Shut down", "shut_down")];
        if self.windows {
            actions.insert(1, ("Restart into Windows", "windows"));
        }
        div().absolute().bottom_0().left_0().right_0().p_6().flex().justify_center().gap_2().children(actions.into_iter().enumerate().map(
            |(index, (label, action))| {
                button(("greeter-power", index), label, Variant::Ghost, Size::Small, theme).on_click(move |_, _, cx| {
                    let api = cx.global::<Session>().api.clone();
                    cx.foreground_executor()
                        .spawn(async move {
                            let _ = api.power_action(action).await;
                        })
                        .detach();
                })
            },
        ))
    }

    fn choose(&mut self, index: usize, cx: &mut Context<Self>) {
        self.chosen = Some(index);
        crate::prefs::preview_person(self.people.get(index).and_then(|p| p.look.as_ref()), cx);
        self.problem = None;
        self.focus_password = true;
        self.password.update(cx, |input, cx| input.clear(cx));
        cx.notify();
    }

    fn back(&mut self, cx: &mut Context<Self>) {
        if self.pending || self.people.len() < 2 {
            return;
        }
        self.chosen = None;
        crate::prefs::preview_person(None, cx);
        self.problem = None;
        self.password.update(cx, |input, cx| input.clear(cx));
        cx.notify();
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(person) = self.chosen.and_then(|i| self.people.get(i)) else {
            return;
        };
        let password = self.password.read(cx).value().to_owned();
        if self.pending || password.is_empty() {
            return;
        }
        let username = person.username.clone();
        let api = cx.global::<Session>().api.clone();
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = api.sign_in(&username, &password).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.pending = false;
                match result {
                    Ok(token) => (this.on_signed_in.clone())(token, window, cx),
                    Err(error) => {
                        this.problem = Some(match error.code.as_str() {
                            "invalid_credentials" => "That password isn't right.".into(),
                            _ => error_text(&error).into(),
                        });
                        this.password.update(cx, |input, cx| input.clear(cx));
                        this.focus_password = true;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn avatar(name: &str, size: f32, theme: &Theme) -> gpui::Div {
    let initial: String = name
        .chars()
        .next()
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_default();
    div()
        .size(px(size))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(theme.accent.color)
        .text_color(gpui::white())
        .font_family(DISPLAY)
        .font_weight(FontWeight::EXTRA_BOLD)
        .text_size(px(size * 0.42))
        .child(initial)
}

/// The arrow next to a password field, which slides in once something is typed.
pub(crate) fn go_button(
    id: &'static str,
    pending: bool,
    theme: &Theme,
    go: impl Fn(&mut Window, &mut App) + 'static,
) -> gpui::AnyElement {
    let button = div()
        .id(id)
        .debug_selector(|| "go".into())
        .size(px(44.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(theme.accent.color)
        .when(!pending, |el| el.cursor_pointer().hover(|el| el.opacity(0.9)))
        .when(pending, |el| el.opacity(0.5))
        .child(icon("arrow-right").size(px(16.)).text_color(gpui::white()))
        .on_click(move |_, window, cx| go(window, cx));
    div()
        .flex()
        .flex_none()
        .justify_end()
        .child(button)
        .with_animation((id, 0usize), motion::ease(), |el, t| el.w(px(52. * t)).opacity(t))
        .into_any_element()
}

impl Greeter {
    fn choosing(&self, theme: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let tiles = self.people.iter().enumerate().map(|(index, person)| {
            let this = cx.entity().downgrade();
            div()
                .id(("person", index))
                .w(px(152.))
                .flex()
                .flex_col()
                .items_center()
                .gap_3()
                .p_4()
                .rounded(px(28.))
                .cursor_pointer()
                .hover(|el| el.bg(theme.foreground.alpha(0.08)))
                .active(|el| el.bg(theme.foreground.alpha(0.12)))
                .child(avatar(&person.name, 96., theme))
                .child(
                    div()
                        .w_full()
                        .text_center()
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(px(16.))
                        .child(person.name.clone()),
                )
                .on_click(move |_, _, cx| {
                    let _ = this.update(cx, |this, cx| this.choose(index, cx));
                })
        });
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap_8()
            .child(
                div()
                    .font_family(DISPLAY)
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .text_size(px(30.))
                    .line_height(px(36.))
                    .child("Who's using this computer?"),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_center()
                    .gap_4()
                    .max_w(px(840.))
                    .children(tiles),
            )
            .into_any_element()
    }

    fn unlocking(
        &self,
        person: &DesktopPerson,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let typed = !self.password.read(cx).value().is_empty();
        let this = cx.entity().downgrade();
        let go = typed.then(|| {
            go_button("sign-in", self.pending, theme, move |window, cx| {
                let _ = this.update(cx, |this, cx| this.submit(window, cx));
            })
        });
        let problem = self.problem.clone().map(|text| {
            div()
                .flex()
                .items_start()
                .gap(px(10.))
                .px_4()
                .py_3()
                .rounded_2xl()
                .bg(theme.destructive.alpha(0.1))
                .text_color(theme.destructive)
                .text_size(px(14.))
                .child(
                    icon("triangle-exclamation")
                        .size(px(14.))
                        .mt(px(2.))
                        .flex_none()
                        .text_color(theme.destructive),
                )
                .child(div().min_w_0().child(text))
        });
        let this = cx.entity().downgrade();
        let back = (self.people.len() > 1).then(|| {
            button("back", "Someone else", Variant::Ghost, Size::Default, theme).on_click(
                move |_, _, cx| {
                    let _ = this.update(cx, |this, cx| this.back(cx));
                },
            )
        });
        div()
            .w_full()
            .max_w(px(360.))
            .flex()
            .flex_col()
            .items_center()
            .gap_5()
            .child(avatar(&person.name, 128., theme))
            .child(
                div()
                    .font_family(DISPLAY)
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .text_size(px(28.))
                    .line_height(px(34.))
                    .text_center()
                    .child(person.name.clone()),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .child(div().flex_1().min_w_0().child(self.password.clone()))
                    .children(go),
            )
            .children(problem)
            .children(back)
            .into_any_element()
    }
}

impl Render for Greeter {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        if self.focus_password && self.chosen.is_some() {
            self.focus_password = false;
            let focus = self.password.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        }
        let (step, content) = match self.chosen.and_then(|i| self.people.get(i)).cloned() {
            Some(person) => (
                1 + self.chosen.unwrap_or(0),
                self.unlocking(&person, &theme, cx),
            ),
            None => (0, self.choosing(&theme, cx)),
        };
        div()
            .id("greeter")
            .size_full()
            .relative()
            .text_color(theme.foreground)
            .child(backdrop(window, cx))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .flex_col()
                    .child(
                        div().w_full().p_6().child(
                            div()
                                .w_full()
                                .max_w(px(1152.))
                                .mx_auto()
                                .child(wordmark(&theme)),
                        ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .items_center()
                            .justify_center()
                            .px_6()
                            .pb(px(80.))
                            .child(
                                div()
                                    .flex()
                                    .justify_center()
                                    .w_full()
                                    .child(content)
                                    .with_animation(
                                        ("greeter-step", step),
                                        motion::ease(),
                                        |el, t| el.opacity(t),
                                    ),
                            ),
                    )
                    .child(self.power(&theme)),
            )
    }
}

#[cfg(test)]
mod tests {
    use api::LookPrefs;
    use gpui::{TestAppContext, VisualTestContext};
    use http_client::FakeHttpClient;

    use super::*;
    use crate::{lock::LockScreen, prefs::{Mode, Prefs}, session::View};

    fn setup(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let prefs = Prefs::new(LookPrefs::default(), Mode::Dark, true, true, Rc::new(|_, _| {}));
            crate::init(cx, prefs).unwrap();
            cx.set_global(Session {
                api: api::Api::new("http://test.example", FakeHttpClient::with_404_response()),
                host: "test.example".into(),
                reauth: None,
                pick_file: None,
                reload: None,
                compositor: None,
                compositor_on: None,
                drops: None,
                view: View::Desktop,
            });
        });
    }

    fn arrow_follows_typing(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        assert!(cx.debug_bounds("go").is_none());
        cx.simulate_input("a");
        cx.run_until_parked();
        assert!(cx.debug_bounds("go").is_some());
        cx.simulate_keystrokes("backspace");
        cx.run_until_parked();
        assert!(cx.debug_bounds("go").is_none());
    }

    #[gpui::test]
    fn the_arrow_shows_once_a_password_is_typed(cx: &mut TestAppContext) {
        setup(cx);
        let ada = DesktopPerson { username: "ada".into(), name: "Ada".into(), look: None };
        let (_, cx) = cx.add_window_view(|_, cx| Greeter::new(vec![ada], |_, _, _| {}, cx));
        arrow_follows_typing(cx);
    }

    #[gpui::test]
    fn the_lock_screen_arrow_does_too(cx: &mut TestAppContext) {
        setup(cx);
        let (_, cx) = cx.add_window_view(|_, cx| LockScreen::new(cx));
        arrow_follows_typing(cx);
    }
}
