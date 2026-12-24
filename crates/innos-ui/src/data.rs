use std::{any::TypeId, collections::HashMap, future::Future, marker::PhantomData, time::Duration};

use api::{Api, ApiError};
use gpui::{AnyEntity, App, AppContext, Context, Entity, Task};

use crate::session::Session;

pub trait Key: 'static {
    type Value: Clone + 'static;
    fn fetch(api: Api) -> impl Future<Output = Result<Self::Value, ApiError>> + 'static;
    fn every(_: Option<&Self::Value>) -> Option<Duration> {
        None
    }
    /// The API areas whose changes make this stale.
    fn areas() -> &'static [&'static str] {
        &[]
    }
}

pub struct Query<K: Key> {
    pub data: Option<K::Value>,
    pub error: Option<ApiError>,
    generation: u64,
    watchers: usize,
    idle: bool,
    task: Option<Task<()>>,
    key: PhantomData<K>,
}

impl<K: Key> Query<K> {
    fn fetch(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        self.idle = false;
        let generation = self.generation;
        let api = cx.global::<Session>().api.clone();
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = K::fetch(api).await;
            let next = this
                .update(cx, |this, cx| {
                    if this.generation != generation {
                        return None;
                    }
                    match result {
                        Ok(value) => {
                            this.data = Some(value);
                            this.error = None;
                        }
                        Err(error) => this.error = Some(error),
                    }
                    cx.notify();
                    K::every(this.data.as_ref())
                })
                .ok()
                .flatten();
            if let Some(wait) = next {
                crate::poll::wait(wait, cx).await;
                let _ = this.update(cx, |this, cx| {
                    if this.generation != generation {
                    } else if this.watchers == 0 {
                        this.idle = true;
                    } else {
                        this.fetch(cx);
                    }
                });
            }
        }));
    }
}

#[derive(Default)]
struct Queries(
    HashMap<TypeId, AnyEntity>,
    Vec<(&'static [&'static str], fn(&mut App))>,
);

impl gpui::Global for Queries {}

pub fn query<K: Key>(cx: &mut App) -> Entity<Query<K>> {
    if let Some(found) = cx.default_global::<Queries>().0.get(&TypeId::of::<K>()) {
        return found.clone().downcast().expect("query type");
    }
    let entity = cx.new(|cx| {
        let mut query = Query::<K> {
            data: None,
            error: None,
            generation: 0,
            watchers: 0,
            idle: false,
            task: None,
            key: PhantomData,
        };
        query.fetch(cx);
        query
    });
    let queries = cx.default_global::<Queries>();
    queries
        .0
        .insert(TypeId::of::<K>(), entity.clone().into_any());
    queries.1.push((K::areas(), refresh::<K>));
    entity
}

pub fn query_ref<K: Key>(cx: &App) -> Option<K::Value> {
    let found = cx
        .try_global::<Queries>()?
        .0
        .get(&TypeId::of::<K>())?
        .clone()
        .downcast::<Query<K>>()
        .ok()?;
    found.read(cx).data.clone()
}

/// Keeps a query fresh for as long as the app runs, for code with no view of its own to watch it from.
pub fn keep<K: Key>(cx: &mut App) -> Entity<Query<K>> {
    let entity = query::<K>(cx);
    entity.update(cx, |query, cx| {
        query.watchers += 1;
        if query.idle {
            query.fetch(cx);
        }
    });
    entity
}

pub fn watch<K: Key, V: 'static>(cx: &mut Context<V>) -> Entity<Query<K>> {
    let entity = query::<K>(cx);
    cx.observe(&entity, |_, _, cx| cx.notify()).detach();
    entity.update(cx, |query, cx| {
        query.watchers += 1;
        if query.idle {
            query.fetch(cx);
        }
    });
    let watched = entity.downgrade();
    cx.on_release(move |_, cx| {
        let _ = watched.update(cx, |query, _| query.watchers -= 1);
    })
    .detach();
    entity
}

pub fn refresh<K: Key>(cx: &mut App) {
    query::<K>(cx).update(cx, |query, cx| query.fetch(cx));
}

pub(crate) fn changed(changed: &crate::sync::Changed, cx: &mut App) {
    let stale: Vec<fn(&mut App)> = cx
        .try_global::<Queries>()
        .map(|q| {
            q.1.iter()
                .filter(|(areas, _)| changed.touches(areas))
                .map(|(_, f)| *f)
                .collect()
        })
        .unwrap_or_default();
    for refresh in stale {
        refresh(cx);
    }
}

pub fn set<K: Key>(value: K::Value, cx: &mut App) {
    query::<K>(cx).update(cx, |query, cx| {
        query.data = Some(value);
        cx.notify();
    });
}

pub fn reset(cx: &mut App) {
    cx.set_global(Queries::default());
}

macro_rules! key {
    ($name:ident, $value:ty, |$api:ident| $fetch:expr $(, every = |$data:ident| $every:expr)? $(, areas = [$($area:literal),*])?) => {
        pub struct $name;

        impl Key for $name {
            type Value = $value;
            fn fetch($api: Api) -> impl Future<Output = Result<Self::Value, ApiError>> + 'static {
                async move { $fetch.await }
            }
            $(fn every($data: Option<&Self::Value>) -> Option<Duration> {
                $every
            })?
            $(fn areas() -> &'static [&'static str] {
                &[$($area),*]
            })?
        }
    };
}

key!(
    Apps,
    Vec<api::Service>,
    |api| api.services(),
    every = |_d| Some(Duration::from_secs(15)),
    areas = ["services", "deploy", "backups"]
);
key!(
    Jobs,
    Vec<api::Job>,
    |api| api.jobs(),
    every = |data| Some(Duration::from_millis(
        if data.is_some_and(|jobs| jobs.iter().any(|j| !j.done)) {
            1500
        } else {
            15_000
        }
    )),
    areas = ["services", "backups", "deploy", "found", "files"]
);
key!(
    Status,
    api::Status,
    |api| async move {
        let status = api.status().await;
        if let Ok(status) = &status {
            crate::place::remember(status);
        }
        status
    },
    areas = ["account", "cloud", "edition", "remote", "machine", "people"]
);
key!(
    SecretsStatus,
    api::SecretsStatus,
    |api| api.secrets_status(),
    areas = ["secrets", "vaults", "keyring", "locked"]
);
key!(
    Store,
    api::Store,
    |api| api.store(),
    every = |data| data.is_none().then_some(Duration::from_secs(30)),
    areas = ["services", "native", "store"]
);
key!(
    AppServices,
    Vec<innos_desktop_protocol::service::ServiceStatus>,
    |api| async move { api.get("/linux/services").await },
    every = |_data| Some(Duration::from_secs(5)),
    areas = ["linux"]
);
key!(
    Linux,
    api::LinuxStatus,
    |api| api.linux(),
    every = |data| Some(Duration::from_millis(
        if data.is_some_and(|s| s.checking || s.busy.iter().any(|b| b.error.is_none())) {
            1500
        } else {
            30_000
        }
    )),
    areas = ["linux"]
);
key!(
    System,
    api::System,
    |api| api.system(),
    every = |_d| Some(Duration::from_secs(5))
);
key!(
    Edition,
    api::EditionState,
    |api| api.edition(),
    every = |_d| Some(Duration::from_secs(10)),
    areas = ["edition"]
);
key!(
    HomeLayout,
    serde_json::Value,
    |api| api.home(),
    areas = ["home"]
);
key!(
    Found,
    api::Found,
    |api| api.found(),
    every = |_d| Some(Duration::from_secs(15)),
    areas = ["found", "services"]
);
key!(
    Backups,
    Vec<api::Backup>,
    |api| api.backups(),
    areas = ["backups", "services"]
);
key!(
    Schedule,
    api::Schedule,
    |api| api.schedule(),
    areas = ["system", "update"]
);
key!(
    Copies,
    api::Copies,
    |api| api.backup_copies(),
    areas = ["backups"]
);
key!(
    BackupPolicies,
    api::BackupPolicies,
    |api| api.backup_policies(),
    areas = ["backups", "services"]
);
key!(
    Offsite,
    api::Offsite,
    |api| api.offsite(),
    every = |data| Some(Duration::from_secs(
        if data.is_some_and(|o| o.status.uploading || o.status.waiting > 0) {
            5
        } else {
            30
        }
    )),
    areas = ["backups"]
);
key!(
    Servers,
    Vec<api::Server>,
    |api| api.servers(),
    every = |_d| Some(Duration::from_secs(15)),
    areas = ["cluster", "servers"]
);
key!(People, api::People, |api| api.people(), areas = ["people"]);
key!(Roles, api::Roles, |api| api.roles(), areas = ["roles", "people"]);
key!(
    Projects,
    Vec<String>,
    |api| async move {
        let view = api.deployment().await?;
        let items = view.items.into_iter().filter_map(|item| item.project);
        let vaults = view.vaults.projects.into_iter().map(|vault| vault.project);
        let names: std::collections::BTreeSet<String> = items.chain(vaults).collect();
        Ok(names.into_iter().collect())
    },
    areas = ["deploy"]
);
key!(
    Native,
    Vec<api::NativeApp>,
    |api| api.native(),
    areas = ["native"]
);
key!(
    DevTokens,
    Vec<api::DevToken>,
    |api| api.dev_tokens(),
    areas = ["dev"]
);
key!(
    Remote,
    api::Remote,
    |api| api.remote(),
    every = |_d| Some(Duration::from_secs(30)),
    areas = ["remote"]
);

pub fn track_jobs(cx: &mut App) {
    let jobs = query::<Jobs>(cx);
    jobs.update(cx, |query, _| query.watchers += 1);
    let mut running: Vec<String> = Vec::new();
    cx.observe(&jobs, move |jobs, cx| {
        let now: Vec<String> = jobs
            .read(cx)
            .data
            .iter()
            .flatten()
            .filter(|j| !j.done)
            .map(|j| j.name.clone())
            .collect();
        let done = running.iter().any(|name| !now.contains(name));
        running = now;
        if done {
            refresh::<Apps>(cx);
            refresh::<Backups>(cx);
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use gpui::TestAppContext;
    use http_client::{FakeHttpClient, Response};

    use super::*;
    use crate::session::View;

    struct Watcher;

    fn session(cx: &mut TestAppContext) -> Arc<AtomicUsize> {
        let fetches = Arc::new(AtomicUsize::new(0));
        let counted = fetches.clone();
        let http = FakeHttpClient::create(move |request| {
            if request.uri().path().ends_with("/system") {
                counted.fetch_add(1, Ordering::SeqCst);
            }
            async { Ok(Response::builder().status(500).body(Default::default())?) }
        });
        cx.update(|cx| {
            cx.set_global(Session {
                api: Api::new("http://test.example", http),
                host: "test.example".into(),
                reauth: None,
                pick_file: None,
                reload: None,
                compositor: None,
                compositor_on: None,
                drops: None,
                view: View::Desktop,
            })
        });
        fetches
    }

    fn tick(cx: &mut TestAppContext, seconds: u64) {
        cx.executor().advance_clock(Duration::from_secs(seconds));
        cx.run_until_parked();
    }

    #[gpui::test]
    fn polling_stops_without_watchers_and_resumes_when_watched(cx: &mut TestAppContext) {
        let fetches = session(cx);
        let watcher = cx.new(|cx| {
            watch::<System, _>(cx);
            Watcher
        });
        cx.run_until_parked();
        assert_eq!(fetches.load(Ordering::SeqCst), 1);
        tick(cx, 5);
        tick(cx, 5);
        assert_eq!(fetches.load(Ordering::SeqCst), 3);

        drop(watcher);
        cx.run_until_parked();
        tick(cx, 5);
        tick(cx, 60);
        assert_eq!(fetches.load(Ordering::SeqCst), 3);

        let _watcher = cx.new(|cx| {
            watch::<System, _>(cx);
            Watcher
        });
        cx.run_until_parked();
        assert_eq!(fetches.load(Ordering::SeqCst), 4);
        tick(cx, 5);
        assert_eq!(fetches.load(Ordering::SeqCst), 5);
    }

    #[gpui::test]
    fn polling_pauses_while_hidden(cx: &mut TestAppContext) {
        let fetches = session(cx);
        let _watcher = cx.new(|cx| {
            watch::<System, _>(cx);
            Watcher
        });
        cx.run_until_parked();
        assert_eq!(fetches.load(Ordering::SeqCst), 1);

        cx.update(|cx| crate::poll::set_visible(false, cx));
        tick(cx, 5);
        tick(cx, 60);
        assert_eq!(fetches.load(Ordering::SeqCst), 1);

        cx.update(|cx| crate::poll::set_visible(true, cx));
        cx.run_until_parked();
        assert_eq!(fetches.load(Ordering::SeqCst), 2);
        tick(cx, 5);
        assert_eq!(fetches.load(Ordering::SeqCst), 3);
    }
}
