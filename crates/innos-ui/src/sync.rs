use std::{collections::HashMap, time::Duration};

use gpui::{App, AppContext, Context, Entity, EventEmitter, Global, Task};

use crate::{data, session::Session};

pub struct Bus;

/// Areas of the API that changed on some server, or `None` when everything may have.
pub struct Changed(Option<Vec<String>>);

impl Changed {
    pub fn touches(&self, areas: &[&str]) -> bool {
        self.0
            .as_ref()
            .is_none_or(|changed| changed.iter().any(|a| a == "*" || areas.contains(&a.as_str())))
    }
}

impl EventEmitter<Changed> for Bus {}

struct Sync {
    bus: Entity<Bus>,
    started: bool,
    cluster: bool,
    pollers: HashMap<Option<String>, Task<()>>,
}

impl Global for Sync {}

fn bus(cx: &mut App) -> Entity<Bus> {
    if let Some(sync) = cx.try_global::<Sync>() {
        return sync.bus.clone();
    }
    let bus = cx.new(|_| Bus);
    cx.set_global(Sync {
        bus: bus.clone(),
        started: false,
        cluster: false,
        pollers: HashMap::new(),
    });
    bus
}

/// Follows changes on this server and every other one in its cluster, for as long as the app runs.
pub fn start(cx: &mut App) {
    bus(cx);
    if std::mem::replace(&mut cx.global_mut::<Sync>().started, true) {
        return;
    }
    let status = data::query::<data::Status>(cx);
    cx.observe(&status, |_, cx| follow(cx)).detach();
    follow(cx);
}

/// Calls `react` whenever one of `areas` changes, wherever the change was made.
pub fn on<V: 'static>(
    areas: &'static [&'static str],
    cx: &mut Context<V>,
    mut react: impl FnMut(&mut V, &mut Context<V>) + 'static,
) {
    let bus = bus(cx);
    cx.subscribe(&bus, move |this, _, changed: &Changed, cx| {
        if changed.touches(areas) {
            react(this, cx);
        }
    })
    .detach();
}

fn follow(cx: &mut App) {
    let server = data::query_ref::<data::Status>(cx).is_some_and(|s| s.server);
    if server && !std::mem::replace(&mut cx.global_mut::<Sync>().cluster, true) {
        let servers = data::keep::<data::Servers>(cx);
        cx.observe(&servers, |_, cx| follow(cx)).detach();
    }
    let mut wanted = vec![None];
    if server {
        let others = data::query_ref::<data::Servers>(cx).unwrap_or_default();
        wanted.extend(others.into_iter().filter(|s| !s.me).map(|s| Some(s.id)));
    }
    let pollers = &mut cx.global_mut::<Sync>().pollers;
    pollers.retain(|server, _| wanted.contains(server));
    let missing: Vec<Option<String>> = wanted
        .into_iter()
        .filter(|s| !pollers.contains_key(s))
        .collect();
    for server in missing {
        let task = poll(server.clone(), cx);
        cx.global_mut::<Sync>().pollers.insert(server, task);
    }
}

fn poll(server: Option<String>, cx: &mut App) -> Task<()> {
    let api = cx.global::<Session>().api.clone();
    cx.spawn(async move |cx| {
        let mut since: Option<(String, u64)> = None;
        let mut failures = 0u32;
        loop {
            let asked = since.as_ref().map(|(epoch, seq)| (epoch.as_str(), *seq));
            match api.changes(server.as_deref(), asked).await {
                Ok(batch) => {
                    failures = 0;
                    let changed = match (batch.reset, batch.areas.is_empty()) {
                        (true, _) => Some(Changed(None)),
                        (false, false) => Some(Changed(Some(batch.areas))),
                        (false, true) => None,
                    };
                    since = Some((batch.epoch, batch.seq));
                    if let Some(changed) = changed {
                        cx.update(|cx| publish(changed, cx));
                    }
                }
                Err(_) => {
                    failures += 1;
                    let wait = Duration::from_secs((1u64 << failures.min(5)).min(30));
                    crate::poll::wait(wait, cx).await;
                }
            }
        }
    })
}

fn publish(changed: Changed, cx: &mut App) {
    data::changed(&changed, cx);
    let bus = bus(cx);
    bus.update(cx, |_, cx| cx.emit(changed));
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use api::Api;
    use gpui::TestAppContext;
    use http_client::{FakeHttpClient, Response};

    use super::*;
    use crate::session::View;

    struct Viewer {
        reloads: usize,
    }

    #[gpui::test]
    fn changes_reach_views_and_stale_queries(cx: &mut TestAppContext) {
        let (polls, people) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (counted, fetched) = (polls.clone(), people.clone());
        let http = FakeHttpClient::create(move |request| {
            let path = request.uri().path().to_owned();
            let query = request.uri().query().unwrap_or_default().to_owned();
            let counted = counted.clone();
            let fetched = fetched.clone();
            async move {
                let body = match path.as_str() {
                    "/api/changes" => match counted.fetch_add(1, Ordering::SeqCst) {
                        0 => r#"{"epoch":"e","seq":0}"#.to_owned(),
                        1 if query == "epoch=e&after=0" => {
                            r#"{"epoch":"e","seq":1,"areas":["files"]}"#.to_owned()
                        }
                        2 => r#"{"epoch":"e","seq":2,"areas":["people"]}"#.to_owned(),
                        _ => futures::future::pending().await,
                    },
                    "/api/people" => {
                        fetched.fetch_add(1, Ordering::SeqCst);
                        return Ok(Response::builder().status(500).body(Default::default())?);
                    }
                    _ => return Ok(Response::builder().status(500).body(Default::default())?),
                };
                Ok(Response::builder().status(200).body(body.into())?)
            }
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
            });
            data::query::<data::People>(cx);
        });
        let viewer = cx.new(|cx| {
            on(&["files"], cx, |this: &mut Viewer, _| this.reloads += 1);
            Viewer { reloads: 0 }
        });
        cx.run_until_parked();
        let before = people.load(Ordering::SeqCst);
        cx.update(start);
        cx.run_until_parked();
        assert_eq!(polls.load(Ordering::SeqCst), 4);
        assert_eq!(viewer.read_with(cx, |v, _| v.reloads), 1);
        assert_eq!(people.load(Ordering::SeqCst), before + 1);
    }
}
