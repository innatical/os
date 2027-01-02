use std::{
    io,
    net::{Ipv4Addr, Ipv6Addr},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use innos_desktop_protocol::{
    AccountPhone, AccountPhones, CompanionEvent, CompanionRequest, Phone, Phones,
};
use innos_nearby::{
    Ask, Code, Computer, Door, HEARTBEAT, Identity, Link, MOST_TEXT, PATIENCE, PublicKey, Refusal,
    SERVICE, Told,
};
use mdns_sd::{ServiceDaemon, ServiceInfo};
use serde::{Deserialize, Serialize};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Notify, Semaphore, mpsc, oneshot, watch},
    task::AbortHandle,
    time::{Instant, sleep, sleep_until, timeout},
};

use crate::{desktop::Desktop, files, machine};

const MOST_CONNECTIONS: usize = 32;
const MOST_NAME: usize = 64;
/// How long a phone can hold a connection without asking for anything.
const IDLE: Duration = Duration::from_secs(60);
/// How long telling the network that the computer left can take.
const GOODBYE: Duration = Duration::from_millis(200);
const CODE_LASTS: Duration = Duration::from_secs(5 * 60);
/// How often to look whether the person's innaticalID or its phones changed.
const LOOK_AGAIN: Duration = Duration::from_secs(60);
/// How old innatical's answer can be when a phone connects that isn't known.
const FRESH: Duration = Duration::from_secs(10);
/// How old it can be when one connects that the innaticalID added, which may be signed out by now.
const STALE: Duration = Duration::from_secs(5 * 60);
const ANSWERS: Duration = Duration::from_secs(30);

/// What innos keeps, where the person's other programs can't read it.
#[derive(Serialize, Deserialize, Clone, PartialEq)]
struct Saved {
    key: String,
    /// Kept the same, so phones find the computer where it was.
    #[serde(default)]
    port: u16,
    #[serde(default)]
    phones: Vec<Paired>,
    /// Whether the person is signed in to an innaticalID, whose phones don't need a code.
    #[serde(default)]
    account: bool,
    /// Keys of the innaticalID's phones that the person doesn't want here.
    #[serde(default)]
    removed: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
struct Paired {
    key: String,
    name: String,
    /// Whether the person's innaticalID added it, and not a code.
    #[serde(default)]
    account: bool,
    #[serde(default)]
    new: bool,
}

impl Paired {
    fn id(&self) -> Option<String> {
        PublicKey::from_text(&self.key).map(|key| key.id())
    }
}

struct Listening {
    port: u16,
    task: AbortHandle,
    announced: Option<ServiceDaemon>,
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.task.abort();
        if let Some(announced) = &self.announced {
            let _ = announced.shutdown();
        }
    }
}

struct Following(AbortHandle);

impl Drop for Following {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Inner {
    saved: Saved,
    code: Option<(Code, Instant)>,
    /// Each open connection of a paired phone. Dropping one closes it.
    open: Vec<(u64, String, oneshot::Sender<()>)>,
    next: u64,
    listening: Option<Listening>,
}

struct Hub {
    desktop: Arc<Desktop>,
    identity: Identity,
    downloads: PathBuf,
    computer: watch::Sender<Computer>,
    /// Wakes the main loop when a phone changed what it has to do.
    changed: Notify,
    inner: Mutex<Inner>,
    /// When innatical was last asked about the person's phones, held while asking.
    asked: tokio::sync::Mutex<Option<Instant>>,
}

/// Works for the compositor until it goes away.
pub async fn run(
    desktop: Arc<Desktop>,
    mut events: mpsc::UnboundedReceiver<CompanionEvent>,
    downloads: PathBuf,
) -> io::Result<()> {
    let saved = loop {
        match events.recv().await {
            None => return Ok(()),
            Some(CompanionEvent::Start { saved }) => break saved,
            Some(_) => {}
        }
    };
    let saved: Option<Saved> = saved.and_then(|saved| {
        serde_json::from_value(saved)
            .inspect_err(|error| tracing::error!(%error, "couldn't read the paired phones"))
            .ok()
    });
    let known = saved.and_then(|s| Some((Identity::from_secret_text(&s.key)?, s)));
    let (identity, saved) = match known {
        Some(known) => known,
        None => {
            let made = Identity::new()?;
            let saved = Saved {
                key: made.secret_text(),
                port: 0,
                phones: Vec::new(),
                account: false,
                removed: Vec::new(),
            };
            (made, saved)
        }
    };
    let hub = Arc::new(Hub {
        desktop,
        identity,
        downloads,
        computer: watch::Sender::new(machine::now(false)),
        changed: Notify::new(),
        inner: Mutex::new(Inner {
            saved,
            code: None,
            open: Vec::new(),
            next: 1,
            listening: None,
        }),
        asked: tokio::sync::Mutex::default(),
    });
    hub.settle().await;
    hub.publish();
    let follower = hub.clone();
    let following = tokio::spawn(async move {
        loop {
            follower.meet(None).await;
            sleep(LOOK_AGAIN).await;
        }
    });
    let _following = Following(following.abort_handle());
    loop {
        let expires = hub.inner().code.as_ref().map(|(_, until)| *until);
        let expired = async {
            match expires {
                Some(until) => sleep_until(until).await,
                None => std::future::pending().await,
            }
        };
        let event = tokio::select! {
            event = events.recv() => match event {
                Some(event) => Some(event),
                None => {
                    if hub.inner().listening.take().is_some() {
                        sleep(GOODBYE).await;
                    }
                    return Ok(());
                }
            },
            () = hub.changed.notified() => None,
            () = expired => Some(CompanionEvent::Pair { on: false }),
            () = sleep(HEARTBEAT) => {
                hub.look(None);
                continue;
            }
        };
        match event {
            Some(CompanionEvent::Locked { locked }) => {
                hub.look(Some(locked));
                if !locked || hub.inner().code.take().is_none() {
                    continue;
                }
            }
            Some(CompanionEvent::Pair { on: true }) => {
                if let Err(error) = hub.show_code().await {
                    tracing::error!(%error, "couldn't start pairing");
                }
            }
            Some(CompanionEvent::Pair { on: false }) => hub.inner().code = None,
            Some(CompanionEvent::Forget { id }) => hub.forget(&id),
            Some(CompanionEvent::Seen { id }) => hub.seen(&id),
            Some(CompanionEvent::Start { .. }) => continue,
            None => {}
        }
        hub.settle().await;
        hub.publish();
    }
}

impl Hub {
    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Tells watching phones if something about the computer changed.
    fn look(&self, locked: Option<bool>) {
        self.computer.send_if_modified(|computer| {
            let now = machine::now(locked.unwrap_or(computer.locked));
            let changed = *computer != now;
            *computer = now;
            changed
        });
    }

    fn locked(&self) -> bool {
        self.computer.borrow().locked
    }

    fn publish(&self) {
        let inner = self.inner();
        let phones = inner.saved.phones.iter().filter_map(|phone| {
            let id = phone.id()?;
            let connected = inner.open.iter().any(|(_, open, _)| *open == id);
            Some(Phone {
                id,
                name: phone.name.clone(),
                connected,
                new: phone.new,
            })
        });
        let phones = Phones {
            phones: phones.collect(),
            code: inner.code.as_ref().map(|(code, _)| code.link()),
        };
        drop(inner);
        self.desktop.tell(&CompanionRequest::Phones(phones));
    }

    fn save(&self) {
        let saved = serde_json::to_value(&self.inner().saved).expect("phones serialize");
        self.desktop.tell(&CompanionRequest::Save { saved });
    }

    /// Takes over the phones on the person's innaticalID. With `within`, innatical is asked again unless it
    /// answered that recently.
    async fn meet(&self, within: Option<Duration>) {
        let mut asked = self.asked.lock().await;
        if within.is_some_and(|within| asked.is_some_and(|at| at.elapsed() < within)) {
            return;
        }
        let request = CompanionRequest::Account {
            key: self.identity.key().text(),
            name: self
                .computer
                .borrow()
                .name
                .chars()
                .take(MOST_NAME)
                .collect(),
            now: within.is_some(),
        };
        let answer = timeout(ANSWERS, self.desktop.ask(&request)).await;
        if within.is_some() {
            *asked = Some(Instant::now());
        }
        let found = match answer {
            Ok(Ok(found)) => serde_json::from_value::<Option<AccountPhones>>(found),
            Ok(Err(error)) => {
                return tracing::debug!(error, "couldn't ask for the innaticalID's phones");
            }
            Err(_) => return tracing::debug!("the innaticalID's phones took too long"),
        };
        match found {
            Ok(found) => self.met(found.map(|found| found.phones)),
            Err(error) => tracing::warn!(%error, "couldn't read the innaticalID's phones"),
        }
    }

    /// Nothing means the person isn't signed in to an innaticalID.
    fn met(&self, found: Option<Vec<AccountPhone>>) {
        {
            let mut inner = self.inner();
            let Inner { saved, open, .. } = &mut *inner;
            let before = saved.clone();
            saved.account = found.is_some();
            let mut found = found.unwrap_or_default();
            found.retain(|phone| PublicKey::from_text(&phone.key).is_some());
            let listed = |key: &String| found.iter().any(|phone| phone.key == *key);
            saved.removed.retain(listed);
            saved
                .phones
                .retain(|phone| !phone.account || listed(&phone.key));
            for AccountPhone { key, name } in found {
                if saved.removed.contains(&key) {
                    continue;
                }
                let name = named(&name);
                match saved.phones.iter_mut().find(|phone| phone.key == key) {
                    Some(known) if known.account => known.name = name,
                    Some(_) => {}
                    None => saved.phones.push(Paired {
                        key,
                        name,
                        account: true,
                        new: true,
                    }),
                }
            }
            if *saved == before {
                return;
            }
            let known: Vec<_> = saved.phones.iter().filter_map(Paired::id).collect();
            open.retain(|(_, id, _)| known.contains(id));
        }
        self.save();
        self.changed.notify_one();
    }

    fn seen(&self, id: &str) {
        for phone in &mut self.inner().saved.phones {
            phone.new &= phone.id().as_deref() != Some(id);
        }
        self.save();
    }

    /// Listens on the network only while there's a phone to hear from, or an innaticalID that can add one.
    async fn settle(self: &Arc<Self>) {
        let wanted = {
            let mut inner = self.inner();
            let saved = &inner.saved;
            let wanted = inner.code.is_some() || saved.account || !saved.phones.is_empty();
            if !wanted {
                inner.listening = None;
            }
            wanted
        };
        if wanted && let Err(error) = self.listen().await {
            tracing::error!(%error, "couldn't listen for phones");
        }
    }

    async fn listen(self: &Arc<Self>) -> io::Result<u16> {
        let before = {
            let inner = self.inner();
            if let Some(listening) = &inner.listening {
                return Ok(listening.port);
            }
            inner.saved.port
        };
        let listener = match bind(before).await {
            Err(_) if before != 0 => bind(0).await?,
            bound => bound?,
        };
        let port = listener.local_addr()?.port();
        let door = Door::new(&self.identity)?;
        let announced = announce(&self.identity.key(), port)
            .inspect_err(|error| tracing::warn!(%error, "phones can't look this computer up"))
            .ok();
        let task = tokio::spawn(self.clone().welcome(listener, door)).abort_handle();
        self.inner().listening = Some(Listening {
            port,
            task,
            announced,
        });
        if port != before {
            self.inner().saved.port = port;
            self.save();
        }
        tracing::info!(port, "listening for phones");
        Ok(port)
    }

    async fn welcome(self: Arc<Self>, listener: TcpListener, door: Door) {
        let room = Arc::new(Semaphore::new(MOST_CONNECTIONS));
        loop {
            let Ok(place) = room.clone().acquire_owned().await else {
                return;
            };
            let stream = match listener.accept().await {
                Ok((stream, _)) => stream,
                Err(error) => {
                    tracing::warn!(%error, "couldn't accept a phone");
                    sleep(Duration::from_secs(1)).await;
                    continue;
                }
            };
            let (hub, door) = (self.clone(), door.clone());
            tokio::spawn(async move {
                let _place = place;
                if let Err(error) = hub.serve(stream, &door).await {
                    tracing::debug!(%error, "a phone's connection ended");
                }
            });
        }
    }

    async fn serve(self: &Arc<Self>, stream: TcpStream, door: &Door) -> io::Result<()> {
        let mut link = door.accept(stream).await?;
        let key = link.key();
        let mut first = None;
        let opened = match self.opened(&key) {
            Some(opened) => opened,
            None => {
                let Some(ask) = timeout(PATIENCE, link.hear::<Ask>()).await?? else {
                    return Ok(());
                };
                if let Ask::Pair { secret, name } = ask {
                    return link.say(&self.admit(&key, &secret, &name)).await;
                }
                self.meet(Some(FRESH)).await;
                let Some(opened) = self.opened(&key) else {
                    return link.say(&no(Refusal::NotPaired)).await;
                };
                first = Some(ask);
                opened
            }
        };
        let (_opened, mut closed) = opened;
        self.publish();
        if self.by_account(&key) {
            let hub = self.clone();
            tokio::spawn(async move { hub.meet(Some(STALE)).await });
        }
        tokio::select! {
            _ = &mut closed => Ok(()),
            ended = self.talk(&mut link, first) => ended,
        }
    }

    fn by_account(&self, key: &PublicKey) -> bool {
        let text = key.text();
        let inner = self.inner();
        inner
            .saved
            .phones
            .iter()
            .any(|phone| phone.account && phone.key == text)
    }

    fn opened(self: &Arc<Self>, key: &PublicKey) -> Option<(Opened, oneshot::Receiver<()>)> {
        let mut inner = self.inner();
        let text = key.text();
        if !inner.saved.phones.iter().any(|phone| phone.key == text) {
            return None;
        }
        let (close, closed) = oneshot::channel();
        let number = inner.next;
        inner.next += 1;
        inner.open.push((number, key.id(), close));
        Some((
            Opened {
                hub: self.clone(),
                number,
            },
            closed,
        ))
    }

    /// Pairs a phone if it has the secret, which then stops working.
    fn admit(&self, phone: &PublicKey, secret: &str, name: &str) -> Told {
        {
            let mut inner = self.inner();
            let right = inner.code.as_ref().is_some_and(|(code, until)| {
                same(code.secret.as_bytes(), secret.as_bytes()) && Instant::now() < *until
            });
            if !right {
                return no(Refusal::OldCode);
            }
            inner.code = None;
            let key = phone.text();
            inner.saved.removed.retain(|removed| *removed != key);
            inner.saved.phones.retain(|phone| phone.key != key);
            inner.saved.phones.push(Paired {
                key,
                name: named(name),
                account: false,
                new: false,
            });
        }
        tracing::info!(?phone, "paired a phone");
        self.save();
        self.changed.notify_one();
        Told::Done
    }

    fn forget(&self, id: &str) {
        {
            let mut inner = self.inner();
            let saved = &mut inner.saved;
            let gone = |phone: &Paired| phone.id().as_deref() == Some(id);
            if saved.account {
                let keys = saved.phones.iter().filter(|phone| gone(phone));
                saved.removed.extend(keys.map(|phone| phone.key.clone()));
            }
            saved.phones.retain(|phone| !gone(phone));
            inner.open.retain(|(_, open, _)| open != id);
        }
        self.save();
    }

    async fn talk(&self, link: &mut Link, mut first: Option<Ask>) -> io::Result<()> {
        loop {
            let ask = match first.take() {
                Some(ask) => Some(ask),
                None => timeout(IDLE, link.hear::<Ask>()).await??,
            };
            let Some(ask) = ask else { return Ok(()) };
            let answer = match ask {
                Ask::Watch => return self.watched(link).await,
                Ask::Pair { secret, name } => self.admit(&link.key(), &secret, &name),
                Ask::Lock => self
                    .answer(CompanionRequest::Lock)
                    .await
                    .map_or_else(no, |_| Told::Done),
                Ask::Copy { text } if text.len() > MOST_TEXT => no(Refusal::TooBig),
                Ask::Copy { text } => self
                    .answer(CompanionRequest::Copy { text })
                    .await
                    .map_or_else(no, |_| Told::Done),
                Ask::Copied => match self.answer(CompanionRequest::Copied).await {
                    Ok(text) => match text.as_str() {
                        Some(text) if text.len() > MOST_TEXT => no(Refusal::TooBig),
                        text => Told::Copied {
                            text: text.map(str::to_owned),
                        },
                    },
                    Err(why) => no(why),
                },
                Ask::File { name, size } => self.file(link, &name, size).await?,
                Ask::Forget => {
                    link.say(&Told::Done).await?;
                    self.forget(&link.key().id());
                    self.changed.notify_one();
                    return Ok(());
                }
            };
            link.say(&answer).await?;
        }
    }

    async fn watched(&self, link: &mut Link) -> io::Result<()> {
        let mut computer = self.computer.subscribe();
        loop {
            let now = computer.borrow_and_update().clone();
            link.say(&Told::Computer(now)).await?;
            tokio::select! {
                changed = computer.changed() => if changed.is_err() { return Ok(()) },
                () = sleep(HEARTBEAT) => {}
                () = link.stirred() => return Ok(()),
            }
        }
    }

    async fn answer(&self, request: CompanionRequest) -> Result<serde_json::Value, Refusal> {
        if self.locked() && request != CompanionRequest::Lock {
            return Err(Refusal::Locked);
        }
        self.desktop.ask(&request).await.map_err(|error| {
            tracing::warn!(error, "the desktop refused a phone");
            Refusal::Failed
        })
    }

    async fn file(&self, link: &mut Link, name: &str, size: u64) -> io::Result<Told> {
        if !files::fits(&self.downloads, size) {
            return Ok(no(Refusal::TooBig));
        }
        link.say(&Told::Ready).await?;
        let name = files::receive(link, &self.downloads, name, size).await?;
        Ok(Told::Saved { name })
    }
}

fn no(why: Refusal) -> Told {
    Told::No { why }
}

fn named(name: &str) -> String {
    let name: String = name
        .chars()
        .filter(|c| !c.is_control())
        .take(MOST_NAME)
        .collect();
    match name.trim() {
        "" => "Phone".into(),
        name => name.to_owned(),
    }
}

/// Compares secrets in the same time wherever they differ.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |differ, (a, b)| differ | (a ^ b)) == 0
}

async fn bind(port: u16) -> io::Result<TcpListener> {
    match TcpListener::bind((Ipv6Addr::UNSPECIFIED, port)).await {
        Ok(listener) => Ok(listener),
        Err(_) => TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).await,
    }
}

/// Lets phones find the computer after its address changed. It only says which key it has.
fn announce(key: &PublicKey, port: u16) -> Result<ServiceDaemon, mdns_sd::Error> {
    let daemon = ServiceDaemon::new()?;
    let id = key.id();
    let nothing: &[(&str, &str)] = &[];
    let service = ServiceInfo::new(
        &format!("{SERVICE}.local."),
        &id,
        &format!("{id}.local."),
        "",
        port,
        nothing,
    )?
    .enable_addr_auto();
    daemon.register(service)?;
    Ok(daemon)
}

struct Opened {
    hub: Arc<Hub>,
    number: u64,
}

impl Drop for Opened {
    fn drop(&mut self) {
        self.hub
            .inner()
            .open
            .retain(|(number, ..)| *number != self.number);
        self.hub.publish();
    }
}

impl Hub {
    async fn show_code(self: &Arc<Self>) -> io::Result<()> {
        let port = self.listen().await?;
        let name = self.computer.borrow().name.clone();
        let code = Code::new(self.identity.key(), name, machine::addresses(port))?;
        self.inner().code = Some((code, Instant::now() + CODE_LASTS));
        Ok(())
    }
}
