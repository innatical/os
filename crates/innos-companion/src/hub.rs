use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, SystemTime},
};

use innos_desktop_protocol::{
    AccountPhone, AccountPhones, CompanionEvent, CompanionRequest, Phone, Phones,
};
use innos_nearby::{
    Ask, Code, Computer, Door, HEARTBEAT, Identity, Link, MOST_TEXT, PATIENCE, PublicKey, Refusal,
    SERVICE, Told, is_local, tidy,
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

/// Connections that haven't shown a key yet, in all and from one address.
const MOST_ARRIVING: usize = 32;
const MOST_FROM_ONE: usize = 8;
/// Connections of phones that aren't paired, which can't take the place of ones that are.
const MOST_STRANGERS: usize = 4;
/// Open connections of each paired phone.
const MOST_PER_PHONE: usize = 8;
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
/// How many seconds phones that the innaticalID added are let in without hearing that they're still on it.
const TRUSTED: i64 = 7 * 24 * 60 * 60;
/// How many seconds pass before hearing from innatical again is worth writing down.
const CHECKED_AGAIN: i64 = 60 * 60;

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
    /// When innatical last said which phones are on the innaticalID, in seconds.
    #[serde(default)]
    checked: i64,
}

impl Saved {
    fn trusts(&self, phone: &Paired) -> bool {
        !phone.account || now() - self.checked < TRUSTED
    }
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
    /// Whether it can read what's copied. Nothing until the person decided.
    #[serde(default)]
    reads: Option<bool>,
    #[serde(default)]
    read_at: Option<i64>,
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
    /// Keys of the phones that are on the person's innaticalID, however they were paired.
    listed: Vec<String>,
    /// Keys of the phones that wait to hear whether they can read what's copied.
    asking: Vec<String>,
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
                checked: 0,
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
            listed: Vec::new(),
            asking: Vec::new(),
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
            Some(CompanionEvent::Allow { id, reads }) => hub.allow(&id, reads),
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
                key: phone.key.clone(),
                account: inner.listed.contains(&phone.key),
                reads: phone.reads,
                asking: inner.asking.contains(&phone.key),
                read_at: phone.read_at,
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
        let found = answer
            .map_err(|_| "it took too long".to_owned())
            .and_then(|answer| answer)
            .and_then(|found| {
                serde_json::from_value::<Option<AccountPhones>>(found).map_err(|e| e.to_string())
            });
        match found {
            Ok(found) => self.met(found.map(|found| found.phones)),
            Err(error) => {
                tracing::debug!(error, "couldn't ask for the innaticalID's phones");
                self.expire();
            }
        }
    }

    /// Hangs up on phones that could have been signed out for a while without this computer hearing of it.
    fn expire(&self) {
        let mut inner = self.inner();
        let Inner { saved, open, .. } = &mut *inner;
        let trusted = saved.phones.iter().filter(|phone| saved.trusts(phone));
        let trusted: Vec<_> = trusted.filter_map(Paired::id).collect();
        open.retain(|(_, id, _)| trusted.contains(id));
    }

    /// Nothing means the person isn't signed in to an innaticalID.
    fn met(&self, found: Option<Vec<AccountPhone>>) {
        {
            let mut inner = self.inner();
            let Inner {
                saved,
                open,
                listed: known,
                asking,
                ..
            } = &mut *inner;
            let before = (saved.clone(), known.clone());
            saved.account = found.is_some();
            if now() - saved.checked > CHECKED_AGAIN {
                saved.checked = now();
            }
            let mut found = found.unwrap_or_default();
            found.retain(|phone| PublicKey::from_text(&phone.key).is_some());
            *known = found.iter().map(|phone| phone.key.clone()).collect();
            let listed = |key: &String| known.contains(key);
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
                        reads: None,
                        read_at: None,
                    }),
                }
            }
            if before.0 == *saved && before.1 == *known {
                return;
            }
            asking.retain(|key| saved.phones.iter().any(|phone| phone.key == *key));
            let paired: Vec<_> = saved.phones.iter().filter_map(Paired::id).collect();
            open.retain(|(_, id, _)| paired.contains(id));
        }
        self.save();
        self.changed.notify_one();
    }

    fn seen(&self, id: &str) {
        {
            let mut inner = self.inner();
            let Inner { saved, asking, .. } = &mut *inner;
            if let Some(phone) = saved
                .phones
                .iter_mut()
                .find(|phone| phone.id().as_deref() == Some(id))
            {
                phone.new = false;
                asking.retain(|key| *key != phone.key);
            }
        }
        self.save();
    }

    fn allow(&self, id: &str, reads: bool) {
        {
            let mut inner = self.inner();
            let Inner { saved, asking, .. } = &mut *inner;
            let mut phones = saved.phones.iter_mut();
            let Some(phone) = phones.find(|phone| phone.id().as_deref() == Some(id)) else {
                return;
            };
            phone.reads = Some(reads);
            asking.retain(|key| *key != phone.key);
        }
        self.save();
    }

    /// Asks the person the first time, which the phone doesn't wait for.
    fn may_read(&self, phone: &PublicKey) -> Result<(), Refusal> {
        if self.locked() {
            return Err(Refusal::Locked);
        }
        let key = phone.text();
        {
            let mut inner = self.inner();
            let Inner { saved, asking, .. } = &mut *inner;
            let paired = saved.phones.iter().find(|phone| phone.key == key);
            match paired.ok_or(Refusal::NotPaired)?.reads {
                Some(true) => return Ok(()),
                Some(false) => return Err(Refusal::NotAllowed),
                None if asking.contains(&key) => return Err(Refusal::Asking),
                None => asking.push(key),
            }
        }
        self.publish();
        Err(Refusal::Asking)
    }

    /// Notes that a phone was given what's copied, for the person to see.
    fn read(&self, phone: &PublicKey) {
        let key = phone.text();
        for phone in &mut self.inner().saved.phones {
            if phone.key == key {
                phone.read_at = Some(now());
            }
        }
        self.save();
        self.publish();
    }

    async fn copied(&self, phone: &PublicKey) -> Result<Told, Refusal> {
        self.may_read(phone)?;
        let text = self.answer(CompanionRequest::Copied).await?;
        let text = text.as_str().map(str::to_owned);
        if text.as_ref().is_some_and(|text| text.len() > MOST_TEXT) {
            return Err(Refusal::TooBig);
        }
        if text.is_some() {
            self.read(phone);
        }
        Ok(Told::Copied { text })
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
        let strangers = Arc::new(Semaphore::new(MOST_STRANGERS));
        let arriving = Arc::new(Mutex::new(Vec::new()));
        loop {
            let (stream, from) = match listener.accept().await {
                Ok((stream, from)) => (stream, from.ip().to_canonical()),
                Err(error) => {
                    tracing::warn!(%error, "couldn't accept a phone");
                    sleep(Duration::from_secs(1)).await;
                    continue;
                }
            };
            if !is_local(from) {
                continue;
            }
            let Some(arrival) = Arrival::new(&arriving, from) else {
                continue;
            };
            let (hub, door, strangers) = (self.clone(), door.clone(), strangers.clone());
            tokio::spawn(async move {
                if let Err(error) = hub.serve(stream, &door, arrival, &strangers).await {
                    tracing::debug!(%error, "a phone's connection ended");
                }
            });
        }
    }

    async fn serve(
        self: &Arc<Self>,
        stream: TcpStream,
        door: &Door,
        arrival: Arrival,
        strangers: &Semaphore,
    ) -> io::Result<()> {
        let mut link = door.accept(stream).await?;
        drop(arrival);
        let key = link.key();
        let mut first = None;
        let opened = match self.opened(&key) {
            Some(opened) => opened,
            None if self.trusted(&key) == Some(true) => return Ok(()),
            None => {
                let Ok(_place) = strangers.try_acquire() else {
                    return Ok(());
                };
                let Some(ask) = timeout(PATIENCE, link.hear::<Ask>()).await?? else {
                    return Ok(());
                };
                if let Ask::Pair { secret, name } = ask {
                    return link.say(&self.admit(&key, &secret, &name)).await;
                }
                self.meet(Some(FRESH)).await;
                let Some(opened) = self.opened(&key) else {
                    let why = match self.trusted(&key) {
                        Some(_) => Refusal::Unchecked,
                        None => Refusal::NotPaired,
                    };
                    return link.say(&no(why)).await;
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

    /// Whether a phone can come in now. Nothing if it isn't paired.
    fn trusted(&self, key: &PublicKey) -> Option<bool> {
        let text = key.text();
        let inner = self.inner();
        let saved = &inner.saved;
        let phone = saved.phones.iter().find(|phone| phone.key == text)?;
        Some(saved.trusts(phone))
    }

    /// Nothing if the phone can't come in, or has too many connections already.
    fn opened(self: &Arc<Self>, key: &PublicKey) -> Option<(Opened, oneshot::Receiver<()>)> {
        if self.trusted(key) != Some(true) {
            return None;
        }
        let mut inner = self.inner();
        let id = key.id();
        let open = inner.open.iter().filter(|(_, phone, _)| *phone == id);
        if open.count() >= MOST_PER_PHONE {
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
                reads: Some(true),
                read_at: None,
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
            let left: Vec<_> = saved.phones.iter().map(|phone| phone.key.clone()).collect();
            inner.asking.retain(|key| left.contains(key));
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
                Ask::Copied => self.copied(&link.key()).await.unwrap_or_else(no),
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
        let Some(_room) = files::Room::hold(&self.downloads, size) else {
            return Ok(no(Refusal::TooBig));
        };
        link.say(&Told::Ready).await?;
        let name = files::receive(link, &self.downloads, name, size).await?;
        Ok(Told::Saved { name })
    }
}

fn now() -> i64 {
    SystemTime::UNIX_EPOCH
        .elapsed()
        .map_or(0, |since| since.as_secs() as i64)
}

fn no(why: Refusal) -> Told {
    Told::No { why }
}

fn named(name: &str) -> String {
    let name: String = tidy(name).chars().take(MOST_NAME).collect();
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

/// A connection that hasn't shown a key yet.
struct Arrival(Arc<Mutex<Vec<IpAddr>>>, IpAddr);

impl Arrival {
    /// Nothing if there are too many, so one device can't keep the others out.
    fn new(arriving: &Arc<Mutex<Vec<IpAddr>>>, from: IpAddr) -> Option<Self> {
        let mut now = arriving.lock().unwrap();
        let same = now.iter().filter(|ip| **ip == from).count();
        if now.len() >= MOST_ARRIVING || same >= MOST_FROM_ONE {
            return None;
        }
        now.push(from);
        drop(now);
        Some(Self(arriving.clone(), from))
    }
}

impl Drop for Arrival {
    fn drop(&mut self) {
        let mut now = self.0.lock().unwrap();
        if let Some(at) = now.iter().position(|ip| *ip == self.1) {
            now.swap_remove(at);
        }
    }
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
