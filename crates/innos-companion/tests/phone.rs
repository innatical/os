//! A phone pairing with a computer and using it, with the test standing in for the compositor.

use std::{
    fs,
    os::unix::net::UnixStream as StdStream,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use innos_companion::{desktop, run};
use innos_desktop_protocol::{
    AccountPhone, AccountPhones, CompanionEvent, CompanionRequest, Envelope, Phones,
};
use innos_nearby::{Ask, Code, Identity, Link, PublicKey, Refusal, Told, connect};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpStream, UnixStream, unix::OwnedWriteHalf},
    sync::watch,
    time::timeout,
};

struct Compositor {
    write: Arc<tokio::sync::Mutex<OwnedWriteHalf>>,
    phones: watch::Receiver<Phones>,
    saved: watch::Receiver<Value>,
    clipboard: Arc<Mutex<Option<String>>>,
    account: Arc<Mutex<Option<AccountPhones>>>,
    downloads: PathBuf,
}

impl Drop for Compositor {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.downloads);
    }
}

async fn line(write: &tokio::sync::Mutex<OwnedWriteHalf>, message: Value) {
    let _ = write
        .lock()
        .await
        .write_all(format!("{message}\n").as_bytes())
        .await;
}

impl Compositor {
    async fn start(test: &str, saved: Option<Value>) -> Self {
        Self::signed_in(test, saved, None).await
    }

    async fn signed_in(test: &str, saved: Option<Value>, account: Option<AccountPhones>) -> Self {
        Self::with(test, saved, Ok(account)).await
    }

    /// With an innaticalID, but without reaching innatical.
    async fn offline(test: &str, saved: Value) -> Self {
        Self::with(test, Some(saved), Err(())).await
    }

    async fn with(
        test: &str,
        saved: Option<Value>,
        account: Result<Option<AccountPhones>, ()>,
    ) -> Self {
        let offline = account.is_err();
        let account = account.unwrap_or_default();
        let (ours, theirs) = StdStream::pair().unwrap();
        let downloads =
            std::env::temp_dir().join(format!("innos-companion-{test}-{}", std::process::id()));
        let (desktop, events) = desktop::connect(theirs).unwrap();
        tokio::spawn(run(desktop, events, downloads.clone()));
        ours.set_nonblocking(true).unwrap();
        let (read, write) = UnixStream::from_std(ours).unwrap().into_split();
        let write = Arc::new(tokio::sync::Mutex::new(write));
        let (told, phones) = watch::channel(Phones::default());
        let (kept, saves) = watch::channel(Value::Null);
        let clipboard = Arc::new(Mutex::new(Some("from the computer".to_owned())));
        let account = Arc::new(Mutex::new(account));
        let (answers, clip, listed) = (write.clone(), clipboard.clone(), account.clone());
        tokio::spawn(async move {
            let mut lines = BufReader::new(read).lines();
            while let Ok(Some(text)) = lines.next_line().await {
                let Envelope { seq, body, .. } = serde_json::from_str(&text).unwrap();
                let mut ok = Value::Null;
                match serde_json::from_value(body).unwrap() {
                    CompanionRequest::Save { saved } => drop(kept.send(saved)),
                    CompanionRequest::Phones(phones) => drop(told.send(phones)),
                    CompanionRequest::Lock => {
                        line(
                            &answers,
                            json!({ "event": CompanionEvent::Locked { locked: true } }),
                        )
                        .await
                    }
                    CompanionRequest::Copy { text } => *clip.lock().unwrap() = Some(text),
                    CompanionRequest::Copied => ok = json!(*clip.lock().unwrap()),
                    CompanionRequest::Account { .. } if offline => {
                        line(&answers, json!({ "seq": seq, "error": "offline" })).await;
                        continue;
                    }
                    CompanionRequest::Account { .. } => ok = json!(*listed.lock().unwrap()),
                }
                line(&answers, json!({ "seq": seq, "ok": ok })).await;
            }
        });
        let this = Self {
            write,
            phones,
            saved: saves,
            clipboard,
            account,
            downloads,
        };
        this.tell(CompanionEvent::Start { saved }).await;
        this
    }

    async fn tell(&self, event: CompanionEvent) {
        line(&self.write, json!({ "event": event })).await;
    }

    async fn until(&self, right: impl FnMut(&Phones) -> bool) -> Phones {
        let mut phones = self.phones.clone();
        let found = timeout(Duration::from_secs(5), phones.wait_for(right)).await;
        found.expect("the phones to change").unwrap().clone()
    }

    async fn code(&self) -> Code {
        self.tell(CompanionEvent::Pair { on: true }).await;
        let mut code = Code::read(&self.until(|p| p.code.is_some()).await.code.unwrap()).unwrap();
        let port = code.addresses.first().map_or_else(
            || self.saved.borrow()["port"].as_u64().unwrap() as u16,
            |a| a.port(),
        );
        code.addresses = vec![([127, 0, 0, 1], port).into()];
        code
    }
}

async fn ask(link: &mut Link, ask: Ask) -> Told {
    link.say(&ask).await.unwrap();
    hear(link).await
}

async fn hear(link: &mut Link) -> Told {
    timeout(Duration::from_secs(5), link.hear())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
}

async fn open(code: &Code, phone: &Identity) -> Link {
    connect(&code.addresses, code.key, phone).await.unwrap()
}

async fn pair(code: &Code, phone: &Identity) -> Told {
    let asked = Ask::Pair {
        secret: code.secret.clone(),
        name: "Sam’s iPhone".into(),
    };
    ask(&mut open(code, phone).await, asked).await
}

fn no(why: Refusal) -> Told {
    Told::No { why }
}

#[tokio::test]
async fn a_phone_pairs_once_per_code() {
    let computer = Compositor::start("pairs", None).await;
    let code = computer.code().await;
    let (phone, other) = (Identity::new().unwrap(), Identity::new().unwrap());

    assert_eq!(
        ask(&mut open(&code, &phone).await, Ask::Copied).await,
        no(Refusal::NotPaired)
    );
    let wrong = Code {
        secret: "guess".into(),
        ..code.clone()
    };
    assert_eq!(pair(&wrong, &phone).await, no(Refusal::OldCode));
    assert_eq!(pair(&code, &phone).await, Told::Done);
    let phones = computer.until(|p| !p.phones.is_empty()).await;
    assert_eq!(
        (phones.phones[0].name.as_str(), phones.code),
        ("Sam’s iPhone", None)
    );
    assert_eq!(pair(&code, &other).await, no(Refusal::OldCode));
    assert_eq!(
        ask(&mut open(&code, &other).await, Ask::Lock).await,
        no(Refusal::NotPaired)
    );

    let again = computer.code().await;
    assert_eq!(pair(&again, &phone).await, Told::Done);
    assert_eq!(computer.until(|p| p.code.is_none()).await.phones.len(), 1);
}

#[tokio::test]
async fn strangers_cant_keep_a_paired_phone_out() {
    let computer = Compositor::start("strangers", None).await;
    let code = computer.code().await;
    let phone = Identity::new().unwrap();
    assert_eq!(pair(&code, &phone).await, Told::Done);

    let mut strangers = Vec::new();
    for _ in 0..4 {
        strangers.push(open(&code, &Identity::new().unwrap()).await);
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut late = open(&code, &Identity::new().unwrap()).await;
    let ended = timeout(Duration::from_secs(2), late.hear::<Told>()).await;
    assert!(!matches!(ended.expect("it to be turned away"), Ok(Some(_))));
    let mut ours = open(&code, &phone).await;
    assert!(matches!(
        ask(&mut ours, Ask::Copied).await,
        Told::Copied { .. }
    ));

    let mut silent = Vec::new();
    for _ in 0..12 {
        silent.push(TcpStream::connect(code.addresses[0]).await.unwrap());
    }
    let mut closed = 0;
    for stream in &mut silent {
        let read = timeout(Duration::from_millis(200), stream.read(&mut [0])).await;
        closed += read.is_ok() as u32;
    }
    assert_eq!(closed, 4);
}

#[tokio::test]
async fn a_paired_phone_copies_and_locks() {
    let computer = Compositor::start("copies", None).await;
    let code = computer.code().await;
    let phone = Identity::new().unwrap();
    pair(&code, &phone).await;

    let mut watching = open(&code, &phone).await;
    let Told::Computer(now) = ask(&mut watching, Ask::Watch).await else {
        panic!()
    };
    assert!(!now.locked && !now.name.is_empty());
    computer
        .until(|p| p.phones.iter().any(|p| p.connected))
        .await;

    let mut link = open(&code, &phone).await;
    let copied = |text: &str| Told::Copied {
        text: Some(text.into()),
    };
    assert_eq!(
        ask(&mut link, Ask::Copied).await,
        copied("from the computer")
    );
    assert_eq!(
        ask(
            &mut link,
            Ask::Copy {
                text: "from the phone".into()
            }
        )
        .await,
        Told::Done
    );
    assert_eq!(
        computer.clipboard.lock().unwrap().as_deref(),
        Some("from the phone")
    );
    let long = "a".repeat(innos_nearby::MOST_TEXT + 1);
    assert_eq!(
        ask(&mut link, Ask::Copy { text: long }).await,
        no(Refusal::TooBig)
    );

    assert_eq!(ask(&mut link, Ask::Lock).await, Told::Done);
    let Told::Computer(now) = hear(&mut watching).await else {
        panic!()
    };
    assert!(now.locked);
    assert_eq!(ask(&mut link, Ask::Copied).await, no(Refusal::Locked));
    assert_eq!(
        ask(&mut link, Ask::Copy { text: "x".into() }).await,
        no(Refusal::Locked)
    );
}

#[tokio::test]
async fn files_land_in_downloads() {
    let computer = Compositor::start("files", None).await;
    let code = computer.code().await;
    let phone = Identity::new().unwrap();
    pair(&code, &phone).await;

    let bytes: Vec<u8> = (0..3_000_000u32).map(|n| n as u8).collect();
    let mut link = open(&code, &phone).await;
    for name in ["../photo.jpg", "photo (2).jpg"] {
        let asked = Ask::File {
            name: "../photo.jpg".into(),
            size: bytes.len() as u64,
        };
        assert_eq!(ask(&mut link, asked).await, Told::Ready);
        link.give(&bytes).await.unwrap();
        link.given().await.unwrap();
        let name = name.trim_start_matches("../").to_owned();
        assert_eq!(hear(&mut link).await, Told::Saved { name: name.clone() });
        assert!(fs::read(computer.downloads.join(name)).unwrap() == bytes);
    }
    assert_eq!(
        ask(
            &mut link,
            Ask::File {
                name: "a".into(),
                size: u64::MAX
            }
        )
        .await,
        no(Refusal::TooBig)
    );

    assert_eq!(
        ask(
            &mut link,
            Ask::File {
                name: "half".into(),
                size: 10
            }
        )
        .await,
        Told::Ready
    );
    link.give(b"half").await.unwrap();
    link.given().await.unwrap();
    drop(link);
    computer.until(|p| !p.phones[0].connected).await;
    assert_eq!(fs::read_dir(&computer.downloads).unwrap().count(), 2);
}

#[tokio::test]
async fn phones_are_kept_until_forgotten() {
    let before = Compositor::start("kept", None).await;
    let code = before.code().await;
    let phone = Identity::new().unwrap();
    pair(&code, &phone).await;
    before.until(|p| !p.phones.is_empty()).await;
    let mut saves = before.saved.clone();
    let saved = saves
        .wait_for(|s| s["phones"].as_array().is_some_and(|p| p.len() == 1))
        .await
        .unwrap()
        .clone();

    let after = Compositor::start("kept-after", Some(saved.clone())).await;
    let id = after.until(|p| p.phones.len() == 1).await.phones[0]
        .id
        .clone();
    let mut saves = after.saved.clone();
    let port = timeout(
        Duration::from_secs(5),
        saves.wait_for(|s| s["port"] != Value::Null),
    )
    .await
    .unwrap()
    .unwrap()["port"]
        .clone();
    let code = Code {
        addresses: vec![([127, 0, 0, 1], port.as_u64().unwrap() as u16).into()],
        ..code
    };
    let mut link = open(&code, &phone).await;
    assert!(matches!(
        ask(&mut link, Ask::Copied).await,
        Told::Copied { .. }
    ));
    after.tell(CompanionEvent::Forget { id }).await;
    after.until(|p| p.phones.is_empty()).await;
    assert!(!matches!(
        timeout(Duration::from_secs(5), link.hear::<Told>())
            .await
            .unwrap(),
        Ok(Some(_))
    ));
    for _ in 0..50 {
        if connect(&code.addresses, code.key, &phone).await.is_err() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("it still listens with no phones left");
}

fn on_account(phones: &[&Identity]) -> Option<AccountPhones> {
    let phones = phones.iter().map(|phone| AccountPhone {
        key: phone.key().text(),
        name: "Sam’s iPhone".into(),
    });
    Some(AccountPhones {
        phones: phones.collect(),
    })
}

impl Compositor {
    /// Where a phone on the same account finds this computer, as innatical and the network tell it.
    async fn place(&self) -> Code {
        let mut saves = self.saved.clone();
        let saved = timeout(
            Duration::from_secs(5),
            saves.wait_for(|s| s["port"].as_u64().is_some_and(|port| port > 0)),
        );
        let saved = saved.await.unwrap().unwrap().clone();
        let key = Identity::from_secret_text(saved["key"].as_str().unwrap())
            .unwrap()
            .key();
        let port = saved["port"].as_u64().unwrap() as u16;
        let key: PublicKey = key;
        Code::new(key, String::new(), vec![([127, 0, 0, 1], port).into()]).unwrap()
    }
}

#[tokio::test]
async fn a_phone_on_the_same_account_needs_no_code() {
    let (phone, stranger) = (Identity::new().unwrap(), Identity::new().unwrap());
    let computer = Compositor::signed_in("account", None, on_account(&[])).await;
    let place = computer.place().await;
    assert!(computer.phones.borrow().phones.is_empty());

    *computer.account.lock().unwrap() = on_account(&[&phone]);
    let mut link = open(&place, &phone).await;
    let text = "hello".to_owned();
    assert_eq!(ask(&mut link, Ask::Copy { text }).await, Told::Done);
    let phones = computer.until(|p| !p.phones.is_empty()).await.phones;
    assert_eq!(
        (
            phones[0].name.as_str(),
            phones[0].new,
            phones[0].account,
            phones[0].reads
        ),
        ("Sam’s iPhone", true, true, None)
    );
    assert_eq!(
        ask(&mut open(&place, &stranger).await, Ask::Lock).await,
        no(Refusal::NotPaired)
    );

    let id = phones[0].id.clone();
    computer.tell(CompanionEvent::Seen { id: id.clone() }).await;
    computer.until(|p| p.phones.iter().all(|p| !p.new)).await;
    computer.tell(CompanionEvent::Forget { id }).await;
    computer.until(|p| p.phones.is_empty()).await;
    assert_eq!(
        ask(&mut open(&place, &phone).await, Ask::Copied).await,
        no(Refusal::NotPaired)
    );
    assert_eq!(pair(&computer.code().await, &phone).await, Told::Done);
    let copied = ask(&mut open(&place, &phone).await, Ask::Copied).await;
    assert!(matches!(copied, Told::Copied { .. }), "{copied:?}");
}

#[tokio::test]
async fn reading_what_was_copied_takes_a_yes() {
    let phone = Identity::new().unwrap();
    let computer = Compositor::signed_in("reads", None, on_account(&[&phone])).await;
    let place = computer.place().await;
    let id = phone.key().id();
    let mut link = open(&place, &phone).await;
    for _ in 0..2 {
        assert_eq!(ask(&mut link, Ask::Copied).await, no(Refusal::Asking));
    }
    computer.until(|p| p.phones[0].asking).await;
    let allow = |reads| CompanionEvent::Allow {
        id: id.clone(),
        reads,
    };
    computer.tell(allow(false)).await;
    computer
        .until(|p| !p.phones[0].asking && p.phones[0].reads == Some(false))
        .await;
    assert_eq!(ask(&mut link, Ask::Copied).await, no(Refusal::NotAllowed));
    assert!(computer.phones.borrow().phones[0].read_at.is_none());

    computer.tell(allow(true)).await;
    computer.until(|p| p.phones[0].reads == Some(true)).await;
    let copied = ask(&mut link, Ask::Copied).await;
    assert!(matches!(copied, Told::Copied { .. }), "{copied:?}");
    computer.until(|p| p.phones[0].read_at.is_some()).await;

    let forget = CompanionEvent::Forget { id: id.clone() };
    computer.tell(forget).await;
    computer.until(|p| p.phones.is_empty()).await;
    assert_eq!(pair(&computer.code().await, &phone).await, Told::Done);
    computer
        .until(|p| {
            p.phones
                .first()
                .is_some_and(|p| p.account && p.reads == Some(true))
        })
        .await;
}

#[tokio::test]
async fn phones_of_an_account_arent_trusted_forever() {
    let (automatic, scanned) = (Identity::new().unwrap(), Identity::new().unwrap());
    let before = Compositor::signed_in("trust", None, on_account(&[&automatic])).await;
    before.until(|p| p.phones.len() == 1).await;
    assert_eq!(pair(&before.code().await, &scanned).await, Told::Done);
    before.until(|p| p.phones.len() == 2).await;
    let mut saves = before.saved.clone();
    let both = |s: &Value| s["phones"].as_array().is_some_and(|p| p.len() == 2);
    let mut saved = saves.wait_for(both).await.unwrap().clone();
    let checked = saved["checked"].as_i64().unwrap();

    const DAY: i64 = 24 * 60 * 60;
    for (days, automatically) in [(6, None), (8, Some(Refusal::Unchecked))] {
        saved["checked"] = json!(checked - days * DAY);
        saved["port"] = json!(0);
        let after = Compositor::offline(&format!("trust-{days}"), saved.clone()).await;
        let place = after.place().await;
        let lock = ask(&mut open(&place, &automatic).await, Ask::Lock).await;
        assert_eq!(lock, automatically.map_or(Told::Done, no), "{days}");
        let lock = ask(&mut open(&place, &scanned).await, Ask::Lock).await;
        assert_eq!(lock, Told::Done);
        assert_eq!(after.phones.borrow().phones.len(), 2);
    }
}

#[tokio::test]
async fn phones_leave_with_their_account() {
    let (signed_out, scanned) = (Identity::new().unwrap(), Identity::new().unwrap());
    let before = Compositor::signed_in("leaves", None, on_account(&[&signed_out])).await;
    before.until(|p| p.phones.len() == 1).await;
    assert_eq!(pair(&before.code().await, &scanned).await, Told::Done);
    before.until(|p| p.phones.len() == 2).await;
    let mut saves = before.saved.clone();
    let both = |s: &Value| s["phones"].as_array().is_some_and(|p| p.len() == 2);
    let saved = saves.wait_for(both).await.unwrap().clone();

    for (name, account) in [("leaves-phone", on_account(&[])), ("leaves-computer", None)] {
        let after = Compositor::signed_in(name, Some(saved.clone()), account).await;
        let left = after.until(|p| p.phones.len() == 1).await.phones;
        assert_eq!(left[0].id, scanned.key().id(), "{name}");
    }
}

#[tokio::test]
async fn a_phone_can_forget_the_computer() {
    let computer = Compositor::start("forgets", None).await;
    let code = computer.code().await;
    let phone = Identity::new().unwrap();
    pair(&code, &phone).await;
    computer.until(|p| !p.phones.is_empty()).await;
    assert_eq!(
        ask(&mut open(&code, &phone).await, Ask::Forget).await,
        Told::Done
    );
    computer.until(|p| p.phones.is_empty()).await;
}
