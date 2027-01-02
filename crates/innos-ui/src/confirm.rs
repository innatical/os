use std::rc::Rc;

use gpui::{
    AnyElement, App, AppContext, Context, Entity, Focusable, FontWeight, IntoElement, ParentElement, Render,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

use crate::{
    dialog,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button},
};

fn plain(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

pub struct TypedName {
    name: SharedString,
    input: Entity<TextInput>,
    focused: bool,
}

impl TypedName {
    pub fn new<T: 'static>(name: impl Into<SharedString>, cx: &mut Context<T>) -> Self {
        let input = cx.new(TextInput::new);
        cx.observe(&input, |_, _, cx| cx.notify()).detach();
        Self { name: name.into(), input, focused: false }
    }

    pub fn matches(&self, cx: &App) -> bool {
        plain(self.input.read(cx).value()) == plain(&self.name)
    }

    pub fn on_submit(&self, submit: impl Fn(&mut Window, &mut App) + 'static, cx: &mut App) {
        self.input.update(cx, |input, _| input.on_submit(submit));
    }

    pub fn field(&mut self, theme: &Theme, window: &mut Window, cx: &mut App) -> AnyElement {
        if !self.focused {
            self.focused = true;
            let focus = self.input.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_x_1()
                    .text_size(px(14.))
                    .text_color(theme.mist)
                    .child("Type")
                    .child(div().font_weight(FontWeight::MEDIUM).text_color(theme.foreground).child(self.name.clone()))
                    .child("to confirm"),
            )
            .child(self.input.clone())
            .into_any_element()
    }
}

type Run = Rc<dyn Fn(&mut Window, &mut App)>;

struct Typed {
    title: SharedString,
    about: SharedString,
    action: SharedString,
    name: TypedName,
    run: Run,
}

impl Typed {
    fn go(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.name.matches(cx) {
            return;
        }
        dialog::close(cx);
        let run = self.run.clone();
        window.defer(cx, move |window, cx| run(window, cx));
    }
}

impl Render for Typed {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let ready = self.name.matches(cx);
        dialog::card(480., &theme)
            .child(dialog::header(self.title.clone(), self.about.clone(), &theme))
            .child(self.name.field(&theme, window, cx))
            .child(dialog::footer([
                button("cancel", "Cancel", Variant::Outline, Size::Default, &theme)
                    .on_click(|_, _, cx| dialog::close(cx))
                    .into_any_element(),
                button("confirm", self.action.clone(), Variant::Destructive, Size::Default, &theme)
                    .disabled(!ready)
                    .when(ready, |el| el.on_click(cx.listener(|this, _, window, cx| this.go(window, cx))))
                    .into_any_element(),
            ]))
    }
}

pub fn typed(
    title: impl Into<SharedString>,
    about: impl Into<SharedString>,
    name: impl Into<SharedString>,
    action: impl Into<SharedString>,
    run: impl Fn(&mut Window, &mut App) + 'static,
    cx: &mut App,
) {
    let (title, about, name, action) = (title.into(), about.into(), name.into(), action.into());
    let view = cx.new(|cx| {
        let name = TypedName::new(name, cx);
        let this = cx.entity().downgrade();
        name.on_submit(
            move |window, cx| {
                let this = this.clone();
                window.defer(cx, move |window, cx| {
                    let _ = this.update(cx, |this: &mut Typed, cx| this.go(window, cx));
                });
            },
            cx,
        );
        Typed { title, about, action, name, run: Rc::new(run) }
    });
    dialog::show(view, cx);
}

#[allow(clippy::too_many_arguments)]
pub fn typed_button(
    id: impl Into<SharedString>,
    label: &'static str,
    title: impl Into<SharedString>,
    about: impl Into<SharedString>,
    name: impl Into<SharedString>,
    disabled: bool,
    theme: &Theme,
    run: impl Fn(&mut App) + Clone + 'static,
) -> AnyElement {
    let (title, about, name) = (title.into(), about.into(), name.into());
    button(id.into(), label, Variant::Outline, Size::Small, theme)
        .disabled(disabled)
        .when(!disabled, |el| {
            el.on_click(move |_, _, cx| {
                let run = run.clone();
                typed(title.clone(), about.clone(), name.clone(), label, move |_, cx| run(cx), cx)
            })
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::plain;

    #[test]
    fn a_name_counts_however_its_spaces_and_capitals_are_typed() {
        assert_eq!(plain(" samsung ssd 990  pro "), plain("Samsung SSD  990 PRO"));
        assert_ne!(plain("shop"), plain("shop-staging"));
        assert_ne!(plain(""), plain("shop"));
    }
}
