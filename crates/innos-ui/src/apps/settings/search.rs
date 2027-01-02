use api::SearchSettings;
use gpui::{Context, IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Window, div};

use super::kit::{action, card, item};
use crate::{
    errors::error_text,
    parts::{pending, problem},
    session::Session,
    theme::Theme,
    widgets::{Disable, switch},
};

pub struct Search {
    settings: Option<Result<SearchSettings, String>>,
    cleared: bool,
}

impl Search {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut this = Self { settings: None, cleared: false };
        this.refresh(cx);
        this
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.cleared = false;
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let found = api.search_settings().await.map_err(|error| error_text(&error).to_string());
            let _ = this.update(cx, |this, cx| {
                this.settings = Some(found);
                cx.notify();
            });
        })
        .detach();
    }

    /// Turns finding files on or off, or what's in `app`.
    fn turn(&mut self, app: Option<String>, on: bool, cx: &mut Context<Self>) {
        let Some(Ok(settings)) = &mut self.settings else { return };
        match &app {
            None => settings.files = on,
            Some(id) => settings.apps.iter_mut().filter(|app| app.id == *id).for_each(|app| app.on = on),
        }
        cx.notify();
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let result = match &app {
                None => api.set_search_files(on).await,
                Some(app) => api.set_search_app(app, on).await,
            };
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = result {
                    this.settings = Some(Err(error_text(&error).to_string()));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn forget(&mut self, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let result = api.forget_picks().await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(_) => this.cleared = true,
                    Err(error) => this.settings = Some(Err(error_text(&error).to_string())),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for Search {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let settings = match &self.settings {
            None => return pending("search-loading", "Loading…", &theme),
            Some(Err(error)) => return problem(error.clone(), &theme).into_any_element(),
            Some(Ok(settings)) => settings,
        };
        let files = settings.files;
        let toggle = switch("search-files", files, false, &theme)
            .on_click(cx.listener(move |this, _, _, cx| this.turn(None, !files, cx)));
        let clear = action("search-forget", if self.cleared { "Cleared" } else { "Clear" }, &theme)
            .disabled(self.cleared)
            .on_click(cx.listener(|this, _, _, cx| this.forget(cx)));
        let mut rows = vec![item("Find files by name", None, toggle, &theme)];
        rows.extend(settings.apps.iter().map(|app| {
            let (id, on) = (app.id.clone(), app.on);
            let toggle = switch(SharedString::from(format!("search-app-{id}")), on, false, &theme)
                .on_click(cx.listener(move |this, _, _, cx| this.turn(Some(id.clone()), !on, cx)));
            item(format!("Find what's in {}", app.name), None, toggle, &theme)
        }));
        rows.push(item("What you've opened from search", Some("Comes first the next time".into()), clear, &theme));
        div().child(card(rows, &theme)).into_any_element()
    }
}
