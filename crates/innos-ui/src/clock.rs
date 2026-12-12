use std::{sync::Arc, time::Duration};

use gpui::{Context, FontFeatures, IntoElement, ParentElement, Render, Styled, Window, div};

pub struct Clock;

impl Clock {
    pub fn new(cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(10))
                    .await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
        Self
    }
}

impl Render for Clock {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .font_features(FontFeatures(Arc::new(vec![("tnum".into(), 1)])))
            .child(jiff::Zoned::now().strftime(crate::format::time()).to_string())
    }
}
