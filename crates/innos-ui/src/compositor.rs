use std::future::Future;

use futures::StreamExt;
use gpui::{App, Context};
use serde_json::Value;

use crate::session::{Session, encode};

pub fn present(cx: &App) -> bool {
    cx.global::<Session>().compositor.is_some()
}

pub fn request(body: Value, cx: &App) -> impl Future<Output = Result<Value, String>> + use<> {
    request_as(None, body, cx)
}

pub fn request_as(view: Option<u32>, body: Value, cx: &App) -> impl Future<Output = Result<Value, String>> + use<> {
    let compositor = cx.global::<Session>().compositor.clone();
    async move {
        match compositor {
            Some(compositor) => compositor(view, body).await,
            None => Err("This only works inside innaticalOS.".to_owned()),
        }
    }
}

/// Which of the compositor's windows each of this program's windows draws.
#[derive(Default)]
struct Views(std::collections::HashMap<gpui::WindowId, u32>);

impl gpui::Global for Views {}

pub fn set_view(window: &gpui::Window, view: Option<u32>, cx: &mut App) {
    if let Some(view) = view {
        cx.default_global::<Views>().0.insert(window.window_handle().window_id(), view);
    }
}

pub fn view_of(window: &gpui::Window, cx: &App) -> Option<u32> {
    cx.try_global::<Views>()?.0.get(&window.window_handle().window_id()).copied()
}

pub fn send(body: Value, cx: &App) {
    send_as(None, body, cx)
}

pub fn send_as(view: Option<u32>, body: Value, cx: &App) {
    let call = request_as(view, body, cx);
    cx.foreground_executor()
        .spawn(async move {
            let _ = call.await;
        })
        .detach();
}

pub fn listen<V: 'static>(cx: &mut Context<V>, on: impl Fn(&mut V, &Value, &mut Context<V>) + 'static) {
    listen_as(None, cx, on)
}

pub fn listen_as<V: 'static>(
    view: Option<u32>,
    cx: &mut Context<V>,
    on: impl Fn(&mut V, &Value, &mut Context<V>) + 'static,
) {
    let Some(subscribe) = cx.global::<Session>().compositor_on.clone() else { return };
    let (sender, mut events) = futures::channel::mpsc::unbounded();
    subscribe(view, Box::new(move |event| {
        let _ = sender.unbounded_send(event);
    }));
    cx.spawn(async move |this, cx| {
        while let Some(event) = events.next().await {
            if this.update(cx, |this, cx| on(this, &event, cx)).is_err() {
                break;
            }
        }
    })
    .detach();
}

pub fn view_url(key: &str, route: &str, cx: &App) -> String {
    let mut path = format!("/?window={}", encode(key));
    if route != "/" && !route.is_empty() {
        path.push_str(&format!("&route={}", encode(route)));
    }
    cx.global::<Session>().api.url(&path)
}
