use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    sync::OnceLock,
    time::Duration,
};

use hyper::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    container,
    providers::{Provided, safe_device},
};
use crate::{
    autoscale::{
        aws_disks::{self, AwsDisks},
        azure_disks::{self, AzureDisks},
        call,
        disks::DigitalOceanDisks,
        google_disks::{self, GoogleDisks},
        plain,
    },
    cluster::DeployChange,
    node::Hosted,
};

pub const DIGITALOCEAN: &str = "digitalocean";
pub const AWS: &str = "aws";
pub const GOOGLE: &str = "google";
pub const AZURE: &str = "azure";
pub const HEAL: Duration = Duration::from_secs(2 * 60);
const MOST: u64 = 16 * 1024;
const GB: u64 = 1 << 30;
const MACHINE_EVERY: Duration = Duration::from_secs(30);
const VOLUME: &str = "innos-disk-";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machine {
    pub cloud: String,
    pub id: String,
    pub zone: String,
    #[serde(default)]
    pub slots: Option<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Disk {
    pub service: String,
    pub volume: String,
    pub cloud: String,
    pub zone: String,
    pub size: u64,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub server: Option<u64>,
    #[serde(default)]
    pub attached: bool,
    #[serde(default)]
    pub machines: BTreeSet<String>,
    #[serde(default)]
    pub ready: bool,
    #[serde(default)]
    pub filled: bool,
    #[serde(default)]
    pub fitted: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// Where the disk is on its server now, for clouds that don't give it a path of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<u32>,
}

pub fn gigabytes(size: &toml::Value) -> Option<u64> {
    let bytes = container::size(size)?;
    (bytes % GB == 0 && (GB..=MOST * GB).contains(&bytes)).then_some(bytes / GB)
}

pub fn supported(cloud: &str) -> bool {
    matches!(cloud, DIGITALOCEAN | AWS | GOOGLE | AZURE)
}

pub fn slots(cloud: &str) -> usize {
    match cloud {
        DIGITALOCEAN | GOOGLE => 15,
        AWS => 11,
        AZURE => 2,
        _ => 0,
    }
}

pub fn device(disk: &Mounted) -> Option<String> {
    let name = Some(&disk.name).filter(|name| plain(name))?;
    match &disk.device {
        Some(device) => Some(device.clone()).filter(|device| safe_device(device)),
        None if disk.cloud == AZURE => Some(format!("/dev/disk/by-uuid/{}", file_system(name)?)),
        None => (disk.cloud == DIGITALOCEAN).then(|| format!("/dev/disk/by-id/scsi-0DO_Volume_{name}")),
    }
}

/// The id a disk's file system gets, so the disk can be found by it in any slot.
pub fn file_system(name: &str) -> Option<String> {
    let id = uuid::Uuid::from_slice(crate::visits::sha256(name).get(..16)?).ok()?;
    Some(id.hyphenated().to_string())
}

pub fn machine() -> Option<Machine> {
    static MACHINE: OnceLock<Machine> = OnceLock::new();
    static ASKING: OnceLock<()> = OnceLock::new();
    ASKING.get_or_init(|| {
        let vendor = super::providers::hardware().vendor;
        if !matches!(vendor.as_str(), "DigitalOcean" | "Amazon EC2" | "Google" | "Microsoft Corporation") {
            return;
        }
        tokio::spawn(async move {
            loop {
                let found = match vendor.as_str() {
                    "DigitalOcean" => droplet().await,
                    "Google" => google_disks::machine().await,
                    "Microsoft Corporation" => azure_disks::machine().await,
                    _ => aws_disks::machine().await,
                };
                if let Some(found) = found {
                    let _ = MACHINE.set(found);
                    return;
                }
                tokio::time::sleep(MACHINE_EVERY).await;
            }
        });
    });
    MACHINE.get().cloned()
}

async fn droplet() -> Option<Machine> {
    let url = "http://169.254.169.254/metadata/v1.json";
    let reply = call(Method::GET, url, &[], Vec::new()).await.ok()?;
    let found = reply.json();
    Some(Machine {
        cloud: DIGITALOCEAN.into(),
        id: found["droplet_id"].as_u64()?.to_string(),
        zone: found["region"].as_str()?.to_owned(),
        slots: None,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub id: String,
    pub size: u64,
    pub on: BTreeSet<String>,
    pub device: Option<String>,
    pub slot: Option<u32>,
}

pub trait DiskCloud: Sync {
    fn named(&self, name: &str, zone: &str) -> impl Future<Output = Result<Option<Found>, String>> + Send;
    fn get(&self, id: &str) -> impl Future<Output = Result<Option<Found>, String>> + Send;
    fn create(&self, name: &str, zone: &str, size: u64) -> impl Future<Output = Result<Found, String>> + Send;
    fn attach(&self, id: &str, zone: &str, machine: &str) -> impl Future<Output = Result<(), String>> + Send;
    fn detach(&self, id: &str, zone: &str, machine: &str) -> impl Future<Output = Result<(), String>> + Send;
    fn resize(&self, id: &str, zone: &str, size: u64) -> impl Future<Output = Result<(), String>> + Send;
    fn delete(&self, id: &str) -> impl Future<Output = Result<(), String>> + Send;
}

pub trait Book: Sync {
    fn disks(&self) -> impl Future<Output = BTreeMap<String, Disk>> + Send;
    fn note(&self, name: &str, disk: Option<&Disk>) -> impl Future<Output = Result<(), String>> + Send;
    fn leading(&self) -> impl Future<Output = bool> + Send;
}

pub struct Want<'a> {
    pub service: &'a str,
    pub volume: &'a str,
    pub size: u64,
    pub server: u64,
    pub machine: &'a Machine,
    pub share: Share,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Share {
    /// The service has one disk, which goes where the service goes.
    One,
    /// Every copy has its own disk. `from` is the server whose disk this copy takes over.
    Each { from: Option<u64> },
}

fn known(disks: BTreeMap<String, Disk>, want: &Want<'_>) -> Option<(String, Disk)> {
    let mut mine = disks.into_iter().filter(|(_, d)| d.service == want.service && d.volume == want.volume);
    let Share::Each { from } = want.share else {
        return mine.next();
    };
    let rank = |disk: &Disk| match disk.server {
        Some(on) if on == want.server => Some(0),
        Some(on) if Some(on) == from => Some(1),
        None if from.is_none() => Some(2),
        _ => None,
    };
    mine.filter_map(|(name, disk)| Some((rank(&disk)?, name, disk)))
        .min_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)))
        .map(|(_, name, disk)| (name, disk))
}

async fn still_leading(book: &impl Book) -> Result<(), String> {
    match book.leading().await {
        true => Ok(()),
        false => Err("Another server leads the cluster now, so it carries on with the disk.".into()),
    }
}

async fn note(book: &impl Book, name: &str, disk: &Disk) -> Result<(), String> {
    still_leading(book).await?;
    book.note(name, Some(disk)).await
}

fn ours(name: &str, disk: &Disk, found: &Found) -> Result<(), String> {
    match found.on.iter().find(|on| !disk.machines.contains(*on)) {
        None => Ok(()),
        Some(stranger) => Err(format!(
            "The disk {name} is attached to the machine {stranger}, and the cluster didn't put it there. Detach it in the cloud account first."
        )),
    }
}

/// Makes the disk if it's new and attaches it to one server, after the cloud confirms no other machine has it.
pub async fn bring(cloud: &impl DiskCloud, book: &impl Book, want: &Want<'_>) -> Result<(String, Disk), String> {
    let (name, mut disk) = match known(book.disks().await, want) {
        Some(known) => known,
        None if matches!(want.share, Share::Each { from: Some(_) }) => {
            return Err(format!("The disk that {} should take over isn't there any more.", want.service));
        }
        None => {
            let id = uuid::Uuid::new_v4().simple().to_string();
            let name = format!("innos-{}", &id[..16]);
            let disk = Disk {
                service: want.service.into(),
                volume: want.volume.into(),
                cloud: want.machine.cloud.clone(),
                zone: want.machine.zone.clone(),
                size: want.size,
                server: (want.share != Share::One).then_some(want.server),
                ..Disk::default()
            };
            note(book, &name, &disk).await?;
            (name, disk)
        }
    };
    if disk.cloud != want.machine.cloud || disk.zone != want.machine.zone {
        return Err(format!("The disk {name} is in {}, and this server isn't.", disk.zone));
    }
    let mut found = match &disk.id {
        Some(id) => cloud.get(id).await?.ok_or_else(|| {
            format!("The disk {name} is gone from the cloud account, so nothing was started without its data.")
        })?,
        None => {
            let found = match cloud.named(&name, &disk.zone).await? {
                Some(found) => found,
                None => cloud.create(&name, &disk.zone, disk.size).await?,
            };
            disk.id = Some(found.id.clone());
            note(book, &name, &disk).await?;
            found
        }
    };
    let id = found.id.clone();
    disk.size = disk.size.max(found.size);
    let target = &want.machine.id;
    let only_here = |found: &Found| found.on.len() == 1 && found.on.contains(target);
    if !only_here(&found) {
        ours(&name, &disk, &found)?;
        disk.server = Some(want.server);
        disk.attached = false;
        disk.machines.insert(target.clone());
        note(book, &name, &disk).await?;
        for on in &found.on {
            cloud.detach(&id, &disk.zone, on).await?;
        }
        if !cloud.get(&id).await?.is_some_and(|now| now.on.is_empty()) {
            return Err(format!("The cloud hasn't confirmed that the disk {name} is detached yet."));
        }
        still_leading(book).await?;
        cloud.attach(&id, &disk.zone, target).await?;
        found = cloud
            .get(&id)
            .await?
            .filter(only_here)
            .ok_or_else(|| format!("The cloud hasn't confirmed that the disk {name} is attached yet."))?;
    }
    if let Some(device) = found.device {
        if disk.device.as_ref().is_some_and(|had| *had != device) {
            return Err(format!(
                "The disk {name} is at {device} now, and it was somewhere else before. A provider has to give a disk the same path every time."
            ));
        }
        disk.device = Some(device);
    }
    disk.slot = found.slot;
    if want.size > disk.size {
        cloud.resize(&id, &disk.zone, want.size).await?;
        disk.size = want.size;
    }
    disk.server = Some(want.server);
    disk.attached = true;
    disk.machines = [target.clone()].into();
    note(book, &name, &disk).await?;
    Ok((name, disk))
}

pub async fn forget(cloud: &impl DiskCloud, book: &impl Book, name: &str, disk: &Disk) -> Result<(), String> {
    let found = match &disk.id {
        Some(id) => cloud.get(id).await?,
        None => cloud.named(name, &disk.zone).await?,
    };
    if let Some(found) = found {
        ours(name, disk, &found)?;
        for on in &found.on {
            cloud.detach(&found.id, &disk.zone, on).await?;
        }
        cloud.delete(&found.id).await?;
    }
    book.note(name, None).await
}

impl Book for Hosted {
    async fn disks(&self) -> BTreeMap<String, Disk> {
        self.cluster.deploy_state().await.unwrap_or_default().disks
    }

    async fn note(&self, name: &str, disk: Option<&Disk>) -> Result<(), String> {
        let change = DeployChange::Disk {
            name: name.to_owned(),
            disk: disk.cloned().map(Box::new),
        };
        self.cluster.deploy_change(change).await.map_err(|e| e.to_string())
    }

    async fn leading(&self) -> bool {
        self.cluster.leading().await
    }
}

pub enum Opened<'a> {
    DigitalOcean(DigitalOceanDisks),
    Aws(AwsDisks),
    Google(GoogleDisks),
    Azure(AzureDisks),
    Provided(Provided<'a>),
}

macro_rules! either {
    ($opened:expr, $cloud:ident => $does:expr) => {
        match $opened {
            Opened::DigitalOcean($cloud) => $does.await,
            Opened::Aws($cloud) => $does.await,
            Opened::Google($cloud) => $does.await,
            Opened::Azure($cloud) => $does.await,
            Opened::Provided($cloud) => $does.await,
        }
    };
}

impl DiskCloud for Opened<'_> {
    async fn named(&self, name: &str, zone: &str) -> Result<Option<Found>, String> {
        either!(self, cloud => cloud.named(name, zone))
    }

    async fn get(&self, id: &str) -> Result<Option<Found>, String> {
        either!(self, cloud => cloud.get(id))
    }

    async fn create(&self, name: &str, zone: &str, size: u64) -> Result<Found, String> {
        either!(self, cloud => cloud.create(name, zone, size))
    }

    async fn attach(&self, id: &str, zone: &str, machine: &str) -> Result<(), String> {
        either!(self, cloud => cloud.attach(id, zone, machine))
    }

    async fn detach(&self, id: &str, zone: &str, machine: &str) -> Result<(), String> {
        either!(self, cloud => cloud.detach(id, zone, machine))
    }

    async fn resize(&self, id: &str, zone: &str, size: u64) -> Result<(), String> {
        either!(self, cloud => cloud.resize(id, zone, size))
    }

    async fn delete(&self, id: &str) -> Result<(), String> {
        either!(self, cloud => cloud.delete(id))
    }
}

pub async fn cloud_of<'a>(server: &'a Hosted, cloud: &str, near: Option<&str>) -> Result<Opened<'a>, String> {
    match cloud {
        DIGITALOCEAN => return DigitalOceanDisks::open(server).await.map(Opened::DigitalOcean),
        AWS => return AwsDisks::open(server).await.map(Opened::Aws),
        GOOGLE => return GoogleDisks::open(server).await.map(Opened::Google),
        AZURE => return AzureDisks::open(server, near).await.map(Opened::Azure),
        _ => {}
    }
    let reading = server.cluster.deploy_reading().await;
    let spec = reading.spec().ok_or("This server can't read the deploy file yet.")?;
    Provided::open(server, spec, cloud).await.map(Opened::Provided)
}

/// Whether the cloud still has a disk. Someone's own provider runs in the cluster, so it can't be asked before the cluster is back.
pub async fn exists(server: &Hosted, name: &str, disk: &Disk) -> Result<bool, String> {
    if !supported(&disk.cloud) {
        return Ok(true);
    }
    let cloud = cloud_of(server, &disk.cloud, None).await?;
    let found = match &disk.id {
        Some(id) => cloud.get(id).await?,
        None => cloud.named(name, &disk.zone).await?,
    };
    Ok(found.is_some())
}

pub async fn bring_all(
    server: &Hosted,
    service: &str,
    wanted: &super::ServiceSpec,
    on: &super::plan::Server,
    installed: bool,
    from: Option<u64>,
) -> Result<Value, String> {
    let machine = on
        .machine_for(wanted.provider.as_deref())
        .ok_or_else(|| match &wanted.provider {
            Some(provider) => format!("The disk provider {provider} can't attach disks to {}.", on.name),
            None => format!("{} isn't on a cloud that can attach disks.", on.name),
        })?;
    let cloud = cloud_of(server, &machine.cloud, Some(&machine.id)).await?;
    let mut mounted = BTreeMap::new();
    for (volume, size) in &wanted.disks {
        let want = Want {
            service,
            volume,
            size: *size,
            server: on.id,
            machine,
            share: match wanted.database {
                Some(_) => Share::Each { from },
                None => Share::One,
            },
        };
        let (name, mut disk) = bring(&cloud, server, &want).await?;
        let prepare = json!({
            "service": service,
            "volume": volume,
            "cloud": disk.cloud,
            "name": name,
            "device": disk.device,
            "slot": disk.slot,
            "size": disk.size,
            "format": !disk.ready,
            "grow": disk.ready && disk.fitted < disk.size,
            "copy": installed && !disk.filled,
        });
        super::run::send(server, on.id, "POST", "/api/deploy/disks/ready".into(), prepare)
            .await
            .map_err(|error| super::run::explained(&error))?;
        if !disk.ready || disk.fitted != disk.size {
            disk.ready = true;
            disk.fitted = disk.size;
            note(server, &name, &disk).await?;
        }
        mounted.insert(volume.clone(), json!({ "cloud": disk.cloud, "name": name, "device": disk.device }));
    }
    Ok(json!(mounted))
}

pub async fn filled(server: &Hosted, service: &str, on: u64) -> Result<(), String> {
    for (name, mut disk) in server.disks().await {
        if disk.service == service && disk.server == Some(on) && disk.ready && !disk.filled {
            disk.filled = true;
            note(server, &name, &disk).await?;
        }
    }
    Ok(())
}

pub async fn let_go(server: &Hosted, service: &str, from: u64) -> innos::error::Result<()> {
    for (name, disk) in server.disks().await {
        if disk.service == service && disk.server == Some(from) {
            let body = json!({ "cloud": disk.cloud, "name": name, "device": disk.device });
            super::run::send(server, from, "POST", "/api/deploy/disks/release".into(), body).await?;
        }
    }
    Ok(())
}

#[derive(Clone, Debug, Deserialize)]
pub struct Mounted {
    pub cloud: String,
    pub name: String,
    #[serde(default)]
    pub device: Option<String>,
}

pub fn volume_name(disk: &str) -> String {
    format!("{VOLUME}{disk}")
}

pub fn on_disks(compose: &str, disks: &BTreeMap<String, Mounted>) -> Option<String> {
    let mut config: Value = serde_json::from_str(compose).ok()?;
    let volumes = config.get_mut("volumes")?.as_object_mut()?;
    for (volume, disk) in disks {
        let device = device(disk)?;
        *volumes.get_mut(volume)? = json!({
            "name": volume_name(&disk.name),
            "driver": "local",
            "driver_opts": { "type": "ext4", "o": "noatime", "device": device },
        });
    }
    serde_json::to_string_pretty(&config).ok()
}

/// A saved compose file with the volumes that are on disks where the service has them now, and what each of those is called.
pub fn kept_on(current: &str, saved: &str) -> Option<(String, BTreeMap<String, String>)> {
    let current: Value = serde_json::from_str(current).ok()?;
    let mut saved: Value = serde_json::from_str(saved).ok()?;
    let mut names = BTreeMap::new();
    for (key, had) in saved.get_mut("volumes")?.as_object_mut()? {
        let now = &current["volumes"][key];
        let Some(name) = now["name"].as_str() else {
            continue;
        };
        let on_disk = |volume: &Value| volume["name"].as_str().is_some_and(is_disk);
        if on_disk(now) || on_disk(had) {
            names.insert(key.clone(), name.to_owned());
            *had = now.clone();
        }
    }
    if names.is_empty() {
        return None;
    }
    Some((serde_json::to_string_pretty(&saved).ok()?, names))
}

/// A saved compose file with ordinary volumes where it had disks, and what each of those is called.
pub fn off_disks(project: &str, saved: &str) -> Option<(String, BTreeMap<String, String>)> {
    let mut saved: Value = serde_json::from_str(saved).ok()?;
    let mut names = BTreeMap::new();
    for (key, volume) in saved.get_mut("volumes")?.as_object_mut()? {
        if volume["name"].as_str().is_some_and(is_disk) {
            let name = format!("{project}_{key}");
            *volume = json!({ "name": name });
            names.insert(key.clone(), name);
        }
    }
    if names.is_empty() {
        return None;
    }
    Some((serde_json::to_string_pretty(&saved).ok()?, names))
}

pub fn is_disk(volume: &str) -> bool {
    volume.starts_with(VOLUME)
}

pub fn uses_disks(compose: &str) -> bool {
    compose.contains(&format!("\"{VOLUME}"))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[derive(Default)]
    struct Account {
        disks: BTreeMap<String, (String, Found)>,
        refuse: BTreeSet<&'static str>,
        slow: bool,
        made: usize,
        twice: bool,
        device: Option<String>,
    }

    #[derive(Default)]
    struct Pretend(Mutex<Account>);

    impl Pretend {
        fn change(&self, with: impl FnOnce(&mut Account)) {
            with(&mut self.0.lock().unwrap());
        }

        fn made(&self) -> usize {
            self.0.lock().unwrap().made
        }

        fn on(&self) -> Vec<String> {
            let account = self.0.lock().unwrap();
            account.disks.values().flat_map(|(_, d)| d.on.clone()).collect()
        }

        fn ask(&self, what: &'static str, id: &str, with: impl FnOnce(&mut Found)) -> Result<(), String> {
            let mut account = self.0.lock().unwrap();
            if account.refuse.contains(what) {
                return Err(format!("the cloud refused to {what}"));
            }
            if account.slow && what == "detach" {
                return Ok(());
            }
            let disk = &mut account.disks.get_mut(id).unwrap().1;
            with(disk);
            let twice = disk.on.len() > 1;
            account.twice |= twice;
            Ok(())
        }
    }

    impl DiskCloud for Pretend {
        async fn named(&self, name: &str, _: &str) -> Result<Option<Found>, String> {
            let account = self.0.lock().unwrap();
            Ok(account.disks.values().find(|(n, _)| n == name).map(|(_, d)| d.clone()))
        }

        async fn get(&self, id: &str) -> Result<Option<Found>, String> {
            Ok(self.0.lock().unwrap().disks.get(id).map(|(_, d)| d.clone()))
        }

        async fn create(&self, name: &str, _: &str, size: u64) -> Result<Found, String> {
            let mut account = self.0.lock().unwrap();
            account.made += 1;
            let found = Found {
                id: format!("id-{}", account.made),
                size,
                on: BTreeSet::new(),
                device: account.device.clone(),
                slot: None,
            };
            account.disks.insert(found.id.clone(), (name.to_owned(), found.clone()));
            match account.refuse.contains("answer") {
                true => Err("the cloud didn't answer in time".into()),
                false => Ok(found),
            }
        }

        async fn attach(&self, id: &str, _: &str, machine: &str) -> Result<(), String> {
            self.ask("attach", id, |disk| {
                disk.on.insert(machine.to_owned());
            })
        }

        async fn detach(&self, id: &str, _: &str, machine: &str) -> Result<(), String> {
            self.ask("detach", id, |disk| {
                disk.on.remove(machine);
            })
        }

        async fn resize(&self, id: &str, _: &str, size: u64) -> Result<(), String> {
            self.ask("resize", id, |disk| disk.size = size)
        }

        async fn delete(&self, id: &str) -> Result<(), String> {
            self.change(|account| drop(account.disks.remove(id)));
            Ok(())
        }
    }

    #[derive(Default)]
    struct Notes {
        disks: Mutex<BTreeMap<String, Disk>>,
        left: Mutex<Option<usize>>,
    }

    impl Notes {
        fn only(&self) -> Disk {
            let disks = self.disks.lock().unwrap();
            assert_eq!(disks.len(), 1);
            disks.values().next().unwrap().clone()
        }

        fn leads_for(&self, notes: Option<usize>) {
            *self.left.lock().unwrap() = notes;
        }
    }

    impl Book for Notes {
        async fn disks(&self) -> BTreeMap<String, Disk> {
            self.disks.lock().unwrap().clone()
        }

        async fn note(&self, name: &str, disk: Option<&Disk>) -> Result<(), String> {
            if let Some(left) = self.left.lock().unwrap().as_mut() {
                *left -= 1;
            }
            let mut disks = self.disks.lock().unwrap();
            match disk {
                Some(disk) => disks.insert(name.to_owned(), disk.clone()),
                None => disks.remove(name),
            };
            Ok(())
        }

        async fn leading(&self) -> bool {
            *self.left.lock().unwrap() != Some(0)
        }
    }

    fn at(id: u64) -> Machine {
        Machine {
            cloud: DIGITALOCEAN.into(),
            id: format!("m{id}"),
            zone: "nyc3".into(),
            slots: None,
        }
    }

    async fn sized(cloud: &Pretend, book: &Notes, server: u64, size: u64) -> Result<(String, Disk), String> {
        let machine = at(server);
        let want = Want {
            service: "web",
            volume: "data",
            size,
            server,
            machine: &machine,
            share: Share::One,
        };
        let done = bring(cloud, book, &want).await;
        assert!(!cloud.0.lock().unwrap().twice, "the disk was on two servers");
        done
    }

    async fn go(cloud: &Pretend, book: &Notes, server: u64) -> Result<(String, Disk), String> {
        sized(cloud, book, server, 10).await
    }

    #[tokio::test]
    async fn moves_the_same_disk_to_another_server() {
        let (cloud, book) = (Pretend::default(), Notes::default());
        let (name, disk) = go(&cloud, &book, 1).await.unwrap();
        assert!(name.starts_with("innos-") && disk.attached);
        assert_eq!(cloud.on(), ["m1"]);
        assert_eq!(go(&cloud, &book, 1).await.unwrap().0, name);
        let (again, disk) = go(&cloud, &book, 2).await.unwrap();
        assert_eq!((again, disk.server), (name, Some(2)));
        assert_eq!(cloud.on(), ["m2"]);
        assert_eq!(cloud.made(), 1);
    }

    #[tokio::test]
    async fn every_copy_of_a_database_has_its_own_disk() {
        let (cloud, book) = (Pretend::default(), Notes::default());
        let copy = async |server: u64, from: Option<u64>| {
            let machine = at(server);
            let want = Want {
                service: "main",
                volume: "data",
                size: 10,
                server,
                machine: &machine,
                share: Share::Each { from },
            };
            bring(&cloud, &book, &want).await
        };
        let first = copy(1, None).await.unwrap().0;
        let second = copy(2, None).await.unwrap().0;
        assert_ne!(first, second);
        assert_eq!((copy(1, None).await.unwrap().0, cloud.made()), (first.clone(), 2));
        let (moved, disk) = copy(3, Some(1)).await.unwrap();
        assert_eq!((moved, disk.server), (first.clone(), Some(3)));
        assert_eq!(copy(3, Some(1)).await.unwrap().0, first, "trying again finds the same disk");
        assert!(copy(4, Some(1)).await.unwrap_err().contains("isn't there any more"));
        assert_eq!((copy(2, None).await.unwrap().0, cloud.made()), (second, 2));
    }

    #[test]
    fn a_restored_backup_stays_on_the_disk_the_service_has_now() {
        let compose = |data: &str| json!({ "volumes": { "data": { "name": data }, "backup": { "name": "b" } } }).to_string();
        let (now, names) = kept_on(&compose("innos-disk-new"), &compose("innos-disk-old")).unwrap();
        assert!(now.contains("innos-disk-new") && !now.contains("innos-disk-old"));
        assert_eq!(names, BTreeMap::from([("data".to_owned(), "innos-disk-new".to_owned())]));
        assert!(kept_on(&compose("innos-disk-new"), &compose("innos-main_data")).is_some());
        assert!(kept_on(&compose("innos-main_data"), &compose("innos-main_data")).is_none());
        assert!(uses_disks(&compose("innos-disk-new")) && !uses_disks(&compose("innos-main_data")));
    }

    #[test]
    fn a_backup_from_a_disk_comes_back_on_an_ordinary_volume() {
        let disk = Mounted { cloud: DIGITALOCEAN.into(), name: "innos-a".into(), device: None };
        let plain = json!({ "volumes": { "data": { "name": "innos-main_data" }, "backup": { "name": "b" } } }).to_string();
        let saved = on_disks(&plain, &[("data".to_owned(), disk)].into()).unwrap();
        assert!(uses_disks(&saved));
        let (now, names) = off_disks("innos-main", &saved).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&now).unwrap(), serde_json::from_str::<Value>(&plain).unwrap());
        assert_eq!(names, BTreeMap::from([("data".to_owned(), "innos-main_data".to_owned())]));
        assert!(off_disks("innos-main", &plain).is_none());
    }

    #[tokio::test]
    async fn a_leader_that_stops_halfway_never_makes_two() {
        for notes in 0..=4 {
            let (cloud, book) = (Pretend::default(), Notes::default());
            book.leads_for(Some(notes));
            let first = go(&cloud, &book, 1).await;
            assert_eq!(first.is_ok(), notes == 4, "{notes}: {first:?}");
            book.leads_for(None);
            go(&cloud, &book, 1).await.unwrap();
            assert_eq!(cloud.made(), 1, "{notes}");

            book.leads_for(Some(1));
            assert!(go(&cloud, &book, 2).await.is_err());
            assert_eq!(book.only().server, Some(2));
            book.leads_for(None);
            go(&cloud, &book, 2).await.unwrap();
            assert_eq!(cloud.on(), ["m2"]);
        }
    }

    #[tokio::test]
    async fn finds_a_disk_whose_creation_was_never_confirmed() {
        let (cloud, book) = (Pretend::default(), Notes::default());
        cloud.change(|account| {
            account.refuse.insert("answer");
        });
        assert!(go(&cloud, &book, 1).await.is_err());
        cloud.change(|account| account.refuse.clear());
        go(&cloud, &book, 1).await.unwrap();
        assert_eq!(cloud.made(), 1);
    }

    #[tokio::test]
    async fn waits_until_the_cloud_confirms_the_disk_is_free() {
        let (cloud, book) = (Pretend::default(), Notes::default());
        go(&cloud, &book, 1).await.unwrap();
        cloud.change(|account| account.slow = true);
        assert!(go(&cloud, &book, 2).await.unwrap_err().contains("detached yet"));
        assert_eq!(cloud.on(), ["m1"]);
        cloud.change(|account| account.slow = false);
        cloud.change(|account| {
            account.refuse.insert("attach");
        });
        assert!(go(&cloud, &book, 2).await.is_err());
        cloud.change(|account| account.refuse.clear());
        go(&cloud, &book, 2).await.unwrap();
        assert_eq!(cloud.on(), ["m2"]);
    }

    #[tokio::test]
    async fn refuses_disks_that_others_attached_or_deleted() {
        let (cloud, book) = (Pretend::default(), Notes::default());
        go(&cloud, &book, 1).await.unwrap();
        cloud.change(|account| {
            for (_, disk) in account.disks.values_mut() {
                disk.on = ["elsewhere".to_owned()].into();
            }
        });
        assert!(go(&cloud, &book, 2).await.unwrap_err().contains("elsewhere"));
        assert_eq!(cloud.on(), ["elsewhere"]);
        cloud.change(|account| account.disks.clear());
        assert!(go(&cloud, &book, 2).await.unwrap_err().contains("is gone"));
        assert_eq!(cloud.made(), 1);
    }

    #[tokio::test]
    async fn stays_in_its_zone_and_only_grows() {
        let (cloud, book) = (Pretend::default(), Notes::default());
        go(&cloud, &book, 1).await.unwrap();
        let far = Machine {
            zone: "ams3".into(),
            ..at(2)
        };
        let want = Want {
            service: "web",
            volume: "data",
            size: 10,
            server: 2,
            machine: &far,
            share: Share::One,
        };
        assert!(bring(&cloud, &book, &want).await.unwrap_err().contains("nyc3"));
        assert_eq!(sized(&cloud, &book, 1, 20).await.unwrap().1.size, 20);
        let (name, disk) = go(&cloud, &book, 1).await.unwrap();
        assert_eq!(disk.size, 20);
        forget(&cloud, &book, &name, &disk).await.unwrap();
        assert!(cloud.on().is_empty() && book.disks().await.is_empty());
    }

    #[tokio::test]
    async fn trying_a_provider_finds_what_it_gets_wrong() {
        let cloud = Pretend::default();
        let tried = super::super::providers::try_out(&cloud, &at(1), "innos-try").await;
        let wrong: Vec<&str> = tried.iter().filter(|t| t.problem.is_some()).map(|t| t.what).collect();
        assert_eq!(wrong, ["Doesn't make it twice"]);

        cloud.change(|account| account.slow = true);
        let tried = super::super::providers::try_out(&cloud, &at(1), "innos-slow").await;
        assert_eq!(tried.last().unwrap().what, "Says that it's free");
        assert_eq!(cloud.on(), ["m1"], "a disk that may still be in use was deleted");
    }

    #[tokio::test]
    async fn remembers_where_a_provider_puts_the_disk() {
        let (cloud, book) = (Pretend::default(), Notes::default());
        cloud.change(|account| account.device = Some("/dev/disk/by-id/acme-1".into()));
        let (_, disk) = go(&cloud, &book, 1).await.unwrap();
        assert_eq!(disk.device.as_deref(), Some("/dev/disk/by-id/acme-1"));
        go(&cloud, &book, 2).await.unwrap();
        cloud.change(|account| {
            for (_, disk) in account.disks.values_mut() {
                disk.device = Some("/dev/sdb".into());
            }
        });
        assert!(go(&cloud, &book, 2).await.unwrap_err().contains("same path"));

        let at = |device: &str| {
            let disk = Mounted { cloud: "acme".into(), name: "innos-a".into(), device: Some(device.into()) };
            super::device(&disk)
        };
        assert_eq!(at("/dev/sdb").as_deref(), Some("/dev/sdb"));
        assert!(at("/dev/x' /etc").is_none() && at("/tmp/x").is_none());
    }

    #[test]
    fn mounts_the_disk_as_the_volume() {
        let compose = json!({ "services": {}, "volumes": { "data": {} } }).to_string();
        let mounted = |name: &str| {
            let disk = Mounted {
                cloud: DIGITALOCEAN.into(),
                name: name.into(),
                device: None,
            };
            BTreeMap::from([("data".to_owned(), disk)])
        };
        let config: Value = serde_json::from_str(&on_disks(&compose, &mounted("innos-a")).unwrap()).unwrap();
        let volume = &config["volumes"]["data"];
        assert_eq!(volume["name"], "innos-disk-innos-a");
        assert_eq!(volume["driver_opts"]["device"], "/dev/disk/by-id/scsi-0DO_Volume_innos-a");
        assert!(on_disks(&compose, &mounted("a; b")).is_none());
        assert!(on_disks("{}", &mounted("innos-a")).is_none());
    }

    #[test]
    fn sizes_are_whole_gigabytes() {
        let size = |text: &str| gigabytes(&toml::Value::String(text.into()));
        assert_eq!(size("10g"), Some(10));
        assert_eq!(size("2048m"), Some(2));
        for bad in ["512m", "0", "20000g", "lots"] {
            assert_eq!(size(bad), None, "{bad}");
        }
    }
}
