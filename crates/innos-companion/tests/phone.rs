//! A phone pairing with a computer and using it, with the test standing in for the compositor.

use std::{
    fs,
    os::unix::net::UnixStream as StdStream,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use innos_companion::{desktop, run};
use innos_desktop_protocol::{CompanionEvent, CompanionRequest, Envelope, Phones};
use innos_nearby::{Ask, Code, Identity, Link, Refusal, Told, connect};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{UnixStream, unix::OwnedWriteHalf},
    sync::watch,
    time::timeout,
};

struct Compositor {
    write: Arc<tokio::sync::Mutex<OwnedWriteHalf>>,
    phones: watch::Receiver<Phones>,
    saved: watch::Receiver<Value>,
    clipboard: Arc<Mutex<Option<String>>>,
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
        let (answers, clip) = (write.clone(), clipboard.clone());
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
                }
                line(&answers, json!({ "seq": seq, "ok": ok })).await;
            }
        });
        let this = Self {
            write,
            phones,
            saved: saves,
            clipboard,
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
