use std::collections::BTreeMap;

use api::{DeployVaults, Deployment};
use gpui::{
    AnyElement, AppContext, Context, Entity, EntityId, FontWeight, InteractiveElement, IntoElement, ParentElement, Render,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

use super::{
    Go, Route,
    shared::{
        AMBER, Busy, Done, Live, amber_text, code, families, fitted, heading, hint, land, list, since, title,
    },
};
use crate::{
    DISPLAY, MONO,
    apps::sidebar,
    color::Color,
    confirm, dialog,
    errors::error_text,
    launch::{admin, may_in},
    parts::{problem, tabular},
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, icon, icon_button},
};

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Shared,
    Service(String),
    Project(String),
}

/// Asks for a secret's value, and its name too when there's none yet.
pub fn ask(target: Target, name: Option<String>, used_by: Vec<String>, live: &Entity<Live>, cx: &mut gpui::App) {
    let live = live.clone();
    let view = cx.new(|cx| SecretDialog::new(target, name, used_by, live, cx));
    dialog::show(view, cx);
}

struct SecretDialog {
    target: Target,
    name: Option<String>,
    used_by: Vec<String>,
    name_input: Entity<TextInput>,
    value: Entity<TextInput>,
    live: Entity<Live>,
    pending: bool,
    problem: Option<SharedString>,
}

async fn replace_shared(api: &api::Api, name: String, value: String) -> Result<(), api::ApiError> {
    let found = api.secrets("server").await?.into_iter().find(|s| s.name == name);
    let note = found.as_ref().map(|s| s.note.clone()).unwrap_or_default();
    let secret = api::Secret { name, value, note };
    match found {
        Some(old) => api.change_secret("server", &old.id, &secret).await?,
        None => api.create_secret("server", &secret).await?,
    };
    Ok(())
}

async fn delete_shared(api: &api::Api, name: &str) -> Result<(), api::ApiError> {
    if let Some(found) = api.secrets("server").await?.into_iter().find(|s| s.name == name) {
        api.delete_secret("server", &found.id).await?;
    }
    Ok(())
}

impl SecretDialog {
    fn new(
        target: Target,
        name: Option<String>,
        used_by: Vec<String>,
        live: Entity<Live>,
        cx: &mut Context<Self>,
    ) -> Self {
        let name_input = cx.new(|cx| TextInput::new(cx).placeholder("DB_PASSWORD").mono());
        let value = cx.new(|cx| TextInput::new(cx).secret());
        let this = cx.entity().downgrade();
        let upper = name_input.clone();
        name_input.update(cx, |field, _| {
            let this = this.clone();
            field.on_change(move |_, cx| {
                let now = upper.read(cx).value().to_owned();
                let big = now.to_uppercase();
                if big != now {
                    upper.update(cx, |f, cx| f.set_value(big, cx));
                }
                let _ = this.update(cx, |_, cx| cx.notify());
            });
        });
        value.update(cx, |field, _| {
            field.on_change(move |_, cx| {
                let _ = this.update(cx, |_, cx| cx.notify());
            })
        });
        Self {
            target,
            name,
            used_by,
            name_input,
            value,
            live,
            pending: false,
            problem: None,
        }
    }

    fn chosen(&self, cx: &gpui::App) -> String {
        self.name
            .clone()
            .unwrap_or_else(|| self.name_input.read(cx).value().trim().to_owned())
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let (name, value) = (self.chosen(cx), self.value.read(cx).value().to_owned());
        if name.is_empty() || value.is_empty() || self.pending {
            return;
        }
        let (api, target, live, replaces) = (
            cx.global::<Session>().api.clone(),
            self.target.clone(),
            self.live.downgrade(),
            self.name.is_some(),
        );
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = match &target {
                Target::Service(app) => api.set_service_secret(app, &name, &value).await.map(Done::View),
                Target::Project(project) => api.set_project_secret(project, &name, &value).await.map(Done::View),
                Target::Shared if replaces => replace_shared(&api, name, value).await.map(|_| Done::Refresh),
                Target::Shared => api
                    .create_secret("server", &api::Secret { name, value, note: String::new() })
                    .await
                    .map(|_| Done::Refresh),
            };
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match result {
                    Ok(done) => {
                        land(&live, done, cx);
                        dialog::close(cx);
                    }
                    Err(error) => this.problem = Some(error_text(&error).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for SecretDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let ready =
            !self.chosen(cx).is_empty() && !self.value.read(cx).value().is_empty() && !self.pending;
        let title = match &self.name {
            None => "Add a secret".to_owned(),
            Some(name) => format!("Set {name}"),
        };
        let about = match (&self.target, self.used_by.len()) {
            (_, 1) => format!("{} restarts with it.", self.used_by[0]),
            (_, 2..) => format!("{} restart with it.", self.used_by.join(", ")),
            (Target::Service(app), _) => format!("Only for {app}."),
            (Target::Project(project), _) => format!("For services in {project} that list it."),
            (Target::Shared, _) => "For any service that lists it.".to_owned(),
        };
        let label = |text: &'static str| {
            div()
                .text_size(px(14.))
                .font_weight(FontWeight::MEDIUM)
                .child(text)
        };
        dialog::card(528., &theme)
            .child(dialog::header(title, about, &theme))
            .when(self.name.is_none(), |el| {
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(label("Name"))
                        .child(self.name_input.clone()),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(label("Value"))
                    .child(self.value.clone()),
            )
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .child(dialog::footer([
                button("cancel", "Cancel", Variant::Outline, Size::Default, &theme)
                    .disabled(self.pending)
                    .on_click(|_, _, cx| dialog::close(cx))
                    .into_any_element(),
                button(
                    "save",
                    if self.pending { "Saving…" } else { "Save" },
                    Variant::Primary,
                    Size::Default,
                    &theme,
                )
                .disabled(!ready)
                .when(ready, |el| {
                    el.on_click(cx.listener(|this, _, _, cx| this.save(cx)))
                })
                .into_any_element(),
            ]))
    }
}

/// Where a secret's value comes from.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Place {
    Project,
    Service(String),
    Shared,
    /// Another vault, which the deploy file names.
    Vault(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Found {
    users: Vec<String>,
    missing: bool,
    set_at: Option<i64>,
}

/// Every secret a project's services use or its vaults hold. Ones without a project only have vaults of their own.
fn secrets_of(project: &str, vaults: &DeployVaults) -> Vec<(String, Place, Found)> {
    let mut found: BTreeMap<(String, Place), Found> = BTreeMap::new();
    for vault in vaults.services.iter().filter(|v| !v.removed && v.project.as_deref().unwrap_or_default() == project) {
        for need in &vault.needs {
            let other = || need.vault.clone().unwrap_or_default();
            let place = match need.from.as_deref() {
                None if need.name.contains('/') => Place::Vault(other()),
                None if project.is_empty() => Place::Service(vault.service.clone()),
                None | Some("project") => Place::Project,
                Some("service") => Place::Service(vault.service.clone()),
                Some("inherited") => Place::Service(other()),
                Some("vault") => Place::Vault(other()),
                Some(_) => Place::Shared,
            };
            let entry = found.entry((need.name.clone(), place)).or_default();
            entry.users.push(vault.service.clone());
            entry.missing |= need.from.is_none();
        }
        for own in &vault.own {
            found.entry((own.name.clone(), Place::Service(vault.service.clone()))).or_default().set_at = Some(own.updated_at);
        }
    }
    for own in vaults.projects.iter().filter(|p| p.project == project).flat_map(|p| &p.own) {
        found.entry((own.name.clone(), Place::Project)).or_default().set_at = Some(own.updated_at);
    }
    let mut found: Vec<_> = found.into_iter().map(|((name, place), found)| (name, place, found)).collect();
    found.sort_by_key(|(_, _, found)| !found.missing);
    found
}

/// How many secrets a project has, and how many of them aren't set.
pub fn counts(project: &str, vaults: &DeployVaults) -> (usize, usize) {
    let found = secrets_of(project, vaults);
    (found.len(), found.iter().filter(|(_, _, f)| f.missing).count())
}

fn short(service: &str, project: &str) -> String {
    service.strip_prefix(project).and_then(|rest| rest.strip_prefix('-')).unwrap_or(service).to_owned()
}

fn locked(theme: &Theme) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap_2()
        .text_size(px(14.))
        .text_color(amber_text(theme))
        .child(icon("lock").size_3().text_color(amber_text(theme)))
        .child("Locked. Unlock it in the Secrets app.")
        .into_any_element()
}

/// One secret on a line: its name, what it's for or where it's from, and what can be done with it.
fn line(
    first: bool,
    name: &str,
    about: impl Into<SharedString>,
    missing: bool,
    set_at: Option<i64>,
    actions: Vec<AnyElement>,
    theme: &Theme,
) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap_3()
        .pl_4()
        .pr_2()
        .min_h(px(48.))
        .text_size(px(14.))
        .when(!first, |el| el.border_t_1().border_color(theme.foreground.alpha(0.1)))
        .child(icon("key").size(px(12.)).flex_none().text_color(if missing { Color::hex(AMBER) } else { theme.mist }))
        .child(div().min_w_0().truncate().font_family(MONO).text_size(px(13.)).child(name.to_owned()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(if missing { amber_text(theme) } else { theme.mist })
                .child(about.into()),
        )
        .children(set_at.map(|at| div().flex_none().text_color(theme.mist).font_features(tabular()).child(since(at))))
        .child(div().flex().flex_none().items_center().gap_1().pr_2().children(actions))
}

fn add_button(id: &'static str, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    button(id, "", Variant::Outline, Size::Small, theme)
        .child(icon("plus").size(px(12.)).text_color(theme.foreground))
        .child("Add")
}

fn set_button(id: String, missing: bool, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    let (label, variant) = if missing { ("Set", Variant::Primary) } else { ("Replace", Variant::Outline) };
    button(SharedString::from(id), label, variant, Size::Small, theme)
}

fn delete_button(
    id: String,
    name: &str,
    about: &'static str,
    disabled: bool,
    theme: &Theme,
    delete: impl Fn(&mut gpui::App) + Clone + 'static,
) -> AnyElement {
    let name = name.to_owned();
    icon_button(SharedString::from(id), "trash", theme)
        .disabled(disabled)
        .when(!disabled, |el| {
            el.on_click(move |_, _, cx| {
                let delete = delete.clone();
                confirm::typed(format!("Delete {name}?"), about, name.clone(), "Delete", move |_, cx| delete(cx), cx)
            })
        })
        .into_any_element()
}

pub struct ServiceSecrets {
    pub app: String,
    live: Entity<Live>,
    pending: bool,
    problem: Option<SharedString>,
}

impl Busy for ServiceSecrets {
    fn busy(&mut self) -> (&mut bool, &mut Option<SharedString>) {
        (&mut self.pending, &mut self.problem)
    }

    fn live(&self) -> Entity<Live> {
        self.live.clone()
    }
}

impl ServiceSecrets {
    pub fn new(app: String, live: Entity<Live>, cx: &mut Context<Self>) -> Self {
        cx.observe(&live, |_, _, cx| cx.notify()).detach();
        Self {
            app,
            live,
            pending: false,
            problem: None,
        }
    }

    fn trash(&self, name: &str, about: &'static str, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        let (app, target) = (self.app.clone(), name.to_owned());
        delete_button(format!("delete-{name}"), name, about, self.pending, theme, move |cx| {
            let (app, name) = (app.clone(), target.clone());
            let _ = this.update(cx, |this, cx| {
                this.act(cx, async move |api| api.delete_service_secret(&app, &name).await.map(Done::View))
            });
        })
    }
}

impl Render for ServiceSecrets {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let Some(view) = self.live.read(cx).view.clone() else {
            return div().into_any_element();
        };
        let vault = view.vaults.services.iter().find(|v| v.service == self.app);
        let needs = vault.map(|v| v.needs.as_slice()).unwrap_or_default();
        let own = vault.map(|v| v.own.as_slice()).unwrap_or_default();
        let project = vault.and_then(|v| v.project.clone());
        let sets = may_in("secrets", project.as_deref(), cx);
        let add = sets.then(|| {
            let (live, app) = (self.live.clone(), self.app.clone());
            add_button("add-service-secret", &theme)
                .on_click(move |_, _, cx| ask(Target::Service(app.clone()), None, Vec::new(), &live, cx))
                .into_any_element()
        });
        let mut section = div().flex().flex_col().gap_3().child(heading("Secrets", add));
        if vault.is_some_and(|v| v.locked) || (view.vaults.locked && needs.iter().any(|n| n.from.is_none())) {
            section = section.child(locked(&theme));
        }
        let mut rows = Vec::new();
        for need in needs {
            let missing = need.from.is_none();
            let mine = need.from.as_deref() == Some("service");
            let other = || need.vault.clone().unwrap_or_default();
            let about = match need.from.as_deref() {
                None => "Not set".to_owned(),
                Some("service") => String::new(),
                Some("inherited" | "vault") => other(),
                Some("project") => project.clone().unwrap_or_default(),
                Some(_) => "Shared".to_owned(),
            };
            let mut actions = Vec::new();
            if sets && !need.name.contains('/') {
                let target = match &project {
                    Some(project) if missing => Target::Project(project.clone()),
                    _ => Target::Service(self.app.clone()),
                };
                let used_by = match &target {
                    Target::Project(project) => waiting_in(&view, project, &need.name),
                    _ => vec![self.app.clone()],
                };
                let (live, name) = (self.live.clone(), need.name.clone());
                let id = format!("set-{}", need.name);
                let set = if missing || mine {
                    set_button(id, missing, &theme)
                } else {
                    button(SharedString::from(id), "Override", Variant::Outline, Size::Small, &theme)
                };
                actions.push(
                    set.on_click(move |_, _, cx| ask(target.clone(), Some(name.clone()), used_by.clone(), &live, cx))
                        .into_any_element(),
                );
            }
            if mine && sets {
                let of_project = view.vaults.projects.iter().filter(|v| Some(&v.project) == project.as_ref());
                let fallback = of_project.flat_map(|v| &v.own).chain(&view.vaults.shared).any(|s| s.name == need.name);
                let about = if fallback {
                    "It restarts with the project's or shared value."
                } else {
                    "It can't be deployed again until it's set."
                };
                actions.push(self.trash(&need.name, about, &theme, cx));
            }
            let set_at = own.iter().find(|o| mine && o.name == need.name).map(|o| o.updated_at);
            rows.push(line(rows.is_empty(), &need.name, about, missing, set_at, actions, &theme));
        }
        for extra in own.iter().filter(|o| !needs.iter().any(|n| n.name == o.name)) {
            let actions = sets.then(|| self.trash(&extra.name, "Nothing uses it.", &theme, cx)).into_iter().collect();
            rows.push(line(rows.is_empty(), &extra.name, "Not used", false, Some(extra.updated_at), actions, &theme));
        }
        section
            .child(if rows.is_empty() { none_listed(&theme) } else { list(&theme).children(rows).into_any_element() })
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .into_any_element()
    }
}

fn none_listed(theme: &Theme) -> AnyElement {
    div()
        .flex()
        .flex_wrap()
        .gap_x_1()
        .text_size(px(14.))
        .text_color(theme.mist)
        .child("None yet. List them under")
        .child(code("secrets", theme))
        .child("in the deploy file.")
        .into_any_element()
}

pub fn waiting_in(view: &Deployment, project: &str, name: &str) -> Vec<String> {
    view.vaults
        .services
        .iter()
        .filter(|v| v.project.as_deref() == Some(project))
        .filter(|v| {
            v.needs.iter().any(|n| {
                n.name == name && matches!(n.from.as_deref(), None | Some("project"))
            })
        })
        .map(|v| v.service.clone())
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub enum At {
    /// Every project, with how many secrets it has.
    Everything,
    Project(String),
    Shared,
}

pub struct SecretsPage {
    at: At,
    live: Entity<Live>,
    go: Go,
    owner: EntityId,
    pending: bool,
    problem: Option<SharedString>,
}

impl Busy for SecretsPage {
    fn busy(&mut self) -> (&mut bool, &mut Option<SharedString>) {
        (&mut self.pending, &mut self.problem)
    }

    fn live(&self) -> Entity<Live> {
        self.live.clone()
    }
}

impl SecretsPage {
    pub fn new(live: Entity<Live>, go: Go, owner: EntityId, cx: &mut Context<Self>) -> Self {
        cx.observe(&live, |_, _, cx| cx.notify()).detach();
        Self {
            at: At::Everything,
            live,
            go,
            owner,
            pending: false,
            problem: None,
        }
    }

    pub fn show(&mut self, at: At, cx: &mut Context<Self>) {
        if self.at != at {
            self.at = at;
            self.problem = None;
            cx.notify();
        }
    }

    fn everything(&self, view: &Deployment, theme: &Theme) -> AnyElement {
        let vaults = &view.vaults;
        let mut projects: Vec<String> =
            families(view).into_iter().flat_map(|f| f.environments).map(|(_, project)| project).collect();
        let held = vaults.services.iter().map(|v| v.project.clone().unwrap_or_default());
        for project in held.chain(vaults.projects.iter().map(|p| p.project.clone())) {
            if !projects.contains(&project) {
                projects.push(project);
            }
        }
        let gone = |project: &str| vaults.services.iter().any(|v| v.removed && v.project.as_deref().unwrap_or_default() == project);
        let mut rows: Vec<(String, usize, usize, Route)> = projects
            .into_iter()
            .map(|project| {
                let (count, missing) = counts(&project, vaults);
                (project, count, missing)
            })
            .filter(|(project, count, _)| !project.is_empty() || *count > 0 || gone(project))
            .map(|(project, count, missing)| (title(&project, view), count, missing, Route::Vault(project)))
            .collect();
        rows.push(("Shared".into(), vaults.shared.len(), 0, Route::Shared));
        let last = rows.len() - 1;
        list(theme)
            .text_size(px(14.))
            .children(rows.into_iter().enumerate().map(|(index, (name, count, missing, route))| {
                let (go, hover) = (self.go.clone(), theme.card_hover);
                fitted(div(), index == 0, index == last)
                    .id(("vault", index))
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .py(px(11.))
                    .when(index > 0, |el| el.border_t_1().border_color(theme.foreground.alpha(0.1)))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .font_features(tabular())
                    .on_click(move |_, _, cx| go(route.clone(), cx))
                    .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::MEDIUM).child(name))
                    .when(missing > 0, |el| {
                        el.child(div().flex_none().text_color(amber_text(theme)).child(format!("{missing} not set")))
                    })
                    .child(div().flex_none().min_w(px(20.)).text_right().text_color(theme.mist).child(count.to_string()))
                    .child(icon("chevron-right").size(px(11.)).flex_none().text_color(theme.mist))
            }))
            .into_any_element()
    }

    fn project(&self, project: &str, view: &Deployment, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let scope = Some(project).filter(|p| !p.is_empty());
        let sets = may_in("secrets", scope, cx);
        let add = scope.filter(|_| sets).map(|project| {
            let (live, target) = (self.live.clone(), Target::Project(project.to_owned()));
            add_button("add-secret", theme)
                .on_click(move |_, _, cx| ask(target.clone(), None, Vec::new(), &live, cx))
                .into_any_element()
        });
        let found = secrets_of(project, &view.vaults);
        let mine = |p: &Option<String>| p.as_deref().unwrap_or_default() == project;
        let shut = view.vaults.locked
            || view.vaults.projects.iter().any(|p| p.project == project && p.locked)
            || view.vaults.services.iter().any(|v| mine(&v.project) && v.locked);
        let rows: Vec<_> = found
            .into_iter()
            .enumerate()
            .map(|(index, (name, place, found))| {
                let users: Vec<String> = found.users.iter().map(|u| short(u, project)).collect();
                let used = if users.is_empty() { "Not used".to_owned() } else { users.join(", ") };
                let about = match &place {
                    Place::Service(app) if scope.is_some() && !users.is_empty() => format!("Only {}", short(app, project)),
                    Place::Shared => format!("{used} · Shared"),
                    Place::Vault(vault) if !vault.is_empty() => format!("{used} · {vault}"),
                    _ => used,
                };
                let target = match place {
                    Place::Project => Some(Target::Project(project.to_owned())),
                    Place::Service(app) => Some(Target::Service(app)),
                    Place::Shared | Place::Vault(_) => None,
                };
                let actions = target.filter(|_| sets).map(|target| self.actions(&name, target, &found, theme, cx));
                line(index == 0, &name, about, found.missing, found.set_at, actions.unwrap_or_default(), theme)
            })
            .collect();
        let removed: Vec<_> = view.vaults.services.iter().filter(|v| v.removed && mine(&v.project)).collect();
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(page_title("Secrets", add, self.owner, cx))
            .when(shut, |el| el.child(locked(theme)))
            .child(if rows.is_empty() { none_listed(theme) } else { list(theme).children(rows).into_any_element() })
            .when(!removed.is_empty(), |el| {
                let rows = removed.into_iter().enumerate().map(|(index, vault)| {
                    let (this, app) = (cx.entity().downgrade(), vault.service.clone());
                    let delete = sets.then(|| {
                        confirm::typed_button(
                            format!("forget-{app}"),
                            "Delete",
                            format!("Delete {app}'s secrets?"),
                            "They can't be brought back.",
                            app.clone(),
                            self.pending,
                            theme,
                            move |cx| {
                                let app = app.clone();
                                let _ = this.update(cx, |this, cx| {
                                    this.act(cx, async move |api| api.forget_service_vault(&app).await.map(Done::View))
                                });
                            },
                        )
                    });
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .px_4()
                        .min_h(px(48.))
                        .text_size(px(14.))
                        .when(index > 0, |el| el.border_t_1().border_color(theme.foreground.alpha(0.1)))
                        .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::MEDIUM).child(vault.service.clone()))
                        .child(div().text_color(theme.mist).child(vault.own.len().to_string()))
                        .children(delete)
                });
                let rows = list(theme).children(rows.collect::<Vec<_>>());
                el.child(div().flex().flex_col().gap_3().pt_4().child(heading("Removed services", None)).child(rows))
            })
            .into_any_element()
    }

    fn actions(
        &self,
        name: &str,
        target: Target,
        found: &Found,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let (live, secret, place, users) = (self.live.clone(), name.to_owned(), target.clone(), found.users.clone());
        let key = match &target {
            Target::Service(app) => format!("{app}-{name}"),
            _ => name.to_owned(),
        };
        let set = set_button(format!("set-{key}"), found.missing, theme)
            .on_click(move |_, _, cx| ask(place.clone(), Some(secret.clone()), users.clone(), &live, cx))
            .into_any_element();
        if found.missing {
            return vec![set];
        }
        let about = match (found.users.is_empty(), &target) {
            (true, Target::Shared) => "No service here uses it.",
            (true, _) => "Nothing uses it.",
            (false, Target::Shared) => "Services that use it can't be deployed again until it's set.",
            (false, _) => "Services use the shared value, or can't be deployed again until it's set.",
        };
        let (this, secret) = (cx.entity().downgrade(), name.to_owned());
        let delete = delete_button(format!("delete-{key}"), name, about, self.pending, theme, move |cx| {
            let (target, name) = (target.clone(), secret.clone());
            let _ = this.update(cx, |this, cx| {
                this.act(cx, async move |api| match &target {
                    Target::Service(app) => api.delete_service_secret(app, &name).await.map(Done::View),
                    Target::Project(project) => api.delete_project_secret(project, &name).await.map(Done::View),
                    Target::Shared => delete_shared(&api, &name).await.map(|_| Done::Refresh),
                })
            });
        });
        vec![set, delete]
    }

    fn shared(&self, view: &Deployment, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let sets = admin(cx);
        let live = self.live.clone();
        let add = sets.then(|| {
            add_button("add-shared", theme)
                .on_click(move |_, _, cx| ask(Target::Shared, None, Vec::new(), &live, cx))
                .into_any_element()
        });
        let rows: Vec<_> = view
            .vaults
            .shared
            .iter()
            .enumerate()
            .map(|(index, secret)| {
                let uses = |v: &&api::ServiceVault| {
                    v.needs.iter().any(|n| n.name == secret.name && matches!(n.from.as_deref(), Some("server" | "shared")))
                };
                let users: Vec<String> = view.vaults.services.iter().filter(uses).map(|v| v.service.clone()).collect();
                let used = if users.is_empty() { "Not used".to_owned() } else { users.join(", ") };
                let found = Found { users, missing: false, set_at: Some(secret.updated_at) };
                let actions = if sets { self.actions(&secret.name, Target::Shared, &found, theme, cx) } else { Vec::new() };
                line(index == 0, &secret.name, used, false, found.set_at, actions, theme)
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(page_title("Shared", add, self.owner, cx))
            .when(view.vaults.locked, |el| el.child(locked(theme)))
            .child(if rows.is_empty() {
                hint("Nothing shared yet.", theme).into_any_element()
            } else {
                list(theme).children(rows).into_any_element()
            })
            .into_any_element()
    }
}

/// Narrow windows already have the title at the top.
fn page_title(title: &'static str, action: Option<AnyElement>, owner: EntityId, cx: &gpui::App) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap_3()
        .when(!sidebar::stacked(owner, cx), |el| {
            el.child(
                div()
                    .font_family(DISPLAY)
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .text_size(px(30.))
                    .line_height(px(38.))
                    .child(title),
            )
        })
        .child(div().flex_1())
        .children(action)
}

impl Render for SecretsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let Some(view) = self.live.read(cx).view.clone() else {
            return div().into_any_element();
        };
        let body = match self.at.clone() {
            At::Everything => self.everything(&view, &theme),
            At::Project(project) => self.project(&project, &view, &theme, cx),
            At::Shared => self.shared(&view, &theme, cx),
        };
        div()
            .flex()
            .flex_col()
            .gap_4()
            .when(self.at == At::Everything && view.vaults.locked, |el| el.child(locked(&theme)))
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .child(body)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use api::{Need, ProjectVault, ServiceVault, VaultedSecret};

    use super::*;

    fn vault(service: &str, project: Option<&str>, needs: &[(&str, Option<&str>)], own: &[&str]) -> ServiceVault {
        let need = |(name, from): &(&str, Option<&str>)| Need {
            name: name.to_string(),
            from: from.map(str::to_owned),
            vault: None,
        };
        ServiceVault {
            service: service.into(),
            project: project.map(str::to_owned),
            needs: needs.iter().map(need).collect(),
            own: own.iter().map(|n| VaultedSecret { name: n.to_string(), updated_at: 5 }).collect(),
            removed: false,
            locked: false,
        }
    }

    #[test]
    fn a_project_lists_each_secret_once_with_missing_ones_first() {
        let vaults = DeployVaults {
            services: vec![
                vault("acme-api", Some("acme"), &[("KEY", Some("project")), ("TOKEN", None), ("DSN", Some("server"))], &[]),
                vault("acme-worker", Some("acme"), &[("KEY", Some("service")), ("TOKEN", None)], &["KEY"]),
                vault("other", None, &[("TOKEN", None)], &[]),
            ],
            projects: vec![ProjectVault {
                project: "acme".into(),
                own: vec![VaultedSecret { name: "KEY".into(), updated_at: 9 }],
                removed: false,
                locked: false,
            }],
            ..Default::default()
        };
        let found = secrets_of("acme", &vaults);
        let names: Vec<_> = found.iter().map(|(name, place, _)| (name.as_str(), place.clone())).collect();
        assert_eq!(
            names,
            [
                ("TOKEN", Place::Project),
                ("DSN", Place::Shared),
                ("KEY", Place::Project),
                ("KEY", Place::Service("acme-worker".into())),
            ]
        );
        assert_eq!(found[0].2.users, ["acme-api", "acme-worker"]);
        assert_eq!(found[2].2.set_at, Some(9));
        assert_eq!(counts("acme", &vaults), (4, 1));
        assert_eq!(secrets_of("", &vaults)[0].1, Place::Service("other".into()));
    }

    #[test]
    fn shortens_a_service_only_after_its_project() {
        assert_eq!(short("acme-api", "acme"), "api");
        assert_eq!(short("acmeapi", "acme"), "acmeapi");
        assert_eq!(short("api", ""), "api");
    }
}
