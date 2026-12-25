use std::time::Duration;

use hyper::{Method, StatusCode};
use serde_json::{Value, json};
use tokio::time::{Instant, sleep};

use super::{
    azure::{API, VERSION, problem, token},
    call, disk_keys, plain,
};
use crate::{
    deploy::disks::{AZURE, DiskCloud, Found, Machine},
    node::Hosted,
};

const METADATA: &str = "http://169.254.169.254/metadata/instance/compute?api-version=2021-02-01";
const DISKS: &str = "2024-03-02";
const POLL: Duration = Duration::from_secs(3);
const WAIT: Duration = Duration::from_secs(5 * 60);
const GONE: &str = "Azure doesn't have the disk or its server any more.";

pub struct AzureDisks {
    token: String,
    /// Where new disks go, which is next to the machines.
    group: Option<String>,
}

fn odd() -> String {
    "Azure's answer made no sense.".into()
}

fn machine_of(found: &Value) -> Option<Machine> {
    let id = found["resourceId"].as_str()?.to_lowercase();
    if !id.contains("/providers/microsoft.compute/virtualmachines/") {
        return None;
    }
    let location = found["location"].as_str().filter(|location| plain(location))?;
    let zone = match found["zone"].as_str() {
        Some(zone) if !zone.is_empty() => format!("{location}-{zone}"),
        _ => location.to_owned(),
    };
    Some(Machine { cloud: AZURE.into(), id, zone, slots: None })
}

pub async fn machine() -> Option<Machine> {
    let headers = [("metadata", "true".to_owned())];
    let mut found = machine_of(&call(Method::GET, METADATA, &headers, Vec::new()).await.ok()?.json())?;
    // Nearly every size takes two disks for each processor.
    let processors = std::thread::available_parallelism().map_or(1, usize::from);
    found.slots = Some((processors * 2).clamp(2, 32));
    Some(found)
}

fn group_of(machine: &str) -> Option<&str> {
    let at = machine.find("/providers/")?;
    Some(&machine[..at]).filter(|group| group.starts_with("/subscriptions/") && group.contains("/resourcegroups/"))
}

fn place(zone: &str) -> (&str, Option<&str>) {
    match zone.rsplit_once('-') {
        Some((location, zone)) => (location, Some(zone)),
        None => (zone, None),
    }
}

fn found(disk: &Value) -> Option<Found> {
    let more = disk["managedByExtended"].as_array().map(Vec::as_slice).unwrap_or_default();
    let on = disk["managedBy"].as_str().into_iter().chain(more.iter().filter_map(Value::as_str));
    Some(Found {
        id: disk["id"].as_str()?.to_lowercase(),
        size: disk["properties"]["diskSizeGB"].as_u64()?,
        on: on.filter(|on| !on.is_empty()).map(str::to_lowercase).collect(),
        device: None,
        slot: None,
    })
}

fn slot(machine: &Value, disk: &str) -> Option<u32> {
    let disks = machine["properties"]["storageProfile"]["dataDisks"].as_array()?;
    let ours = |d: &&Value| d["managedDisk"]["id"].as_str().is_some_and(|id| id.eq_ignore_ascii_case(disk));
    u32::try_from(disks.iter().find(ours)?["lun"].as_u64()?).ok()
}

fn made(disk: &Value) -> bool {
    disk["properties"]["provisioningState"] == "Succeeded"
}

impl AzureDisks {
    /// near: a machine whose resource group new disks go in.
    pub async fn open(server: &Hosted, near: Option<&str>) -> Result<Self, String> {
        let names = ["AZURE_TENANT_ID", "AZURE_CLIENT_ID", "AZURE_CLIENT_SECRET"];
        let keys = disk_keys(server, &names).await?;
        let [tenant, id, secret] = names.map(|name| keys.get(name));
        let tenant = tenant?;
        if !plain(tenant) {
            return Err("AZURE_TENANT_ID isn't valid.".into());
        }
        let here = crate::deploy::disks::machine().filter(|m| m.cloud == AZURE).map(|m| m.id);
        let near = near.map(str::to_owned).or(here);
        Ok(Self {
            token: token(tenant, id?, secret?).await?,
            group: near.as_deref().and_then(group_of).map(str::to_owned),
        })
    }

    async fn send(&self, method: Method, url: &str, body: Option<Value>) -> Result<super::Reply, String> {
        let headers = [
            ("authorization", format!("Bearer {}", self.token)),
            ("content-type", "application/json".to_owned()),
        ];
        let body = body.map(|b| b.to_string().into_bytes()).unwrap_or_default();
        call(method, url, &headers, body).await
    }

    async fn get_at(&self, id: &str, version: &str) -> Result<Option<Value>, String> {
        let reply = self.send(Method::GET, &format!("{API}{id}?api-version={version}"), None).await?;
        match reply.status {
            StatusCode::NOT_FOUND => Ok(None),
            status if status.is_success() => Ok(Some(reply.json())),
            _ => Err(format!("Azure said: {}", problem(&reply))),
        }
    }

    /// Asks for a change and waits until Azure says how it went.
    async fn change(&self, method: Method, path: &str, version: &str, body: Option<Value>) -> Result<(), String> {
        let mut reply = self.send(method, &format!("{API}{path}?api-version={version}"), body).await?;
        let mut follow = None;
        let started = Instant::now();
        loop {
            match reply.status {
                StatusCode::ACCEPTED => {}
                StatusCode::NOT_FOUND => return Err(GONE.into()),
                status if status.is_success() => return Ok(()),
                _ => return Err(format!("Azure said: {}", problem(&reply))),
            }
            follow = reply.location.filter(|url| url.starts_with(&format!("{API}/"))).or(follow);
            // Without an address to follow, what callers check afterwards has the last word.
            let Some(url) = &follow else { return Ok(()) };
            if started.elapsed() > WAIT {
                return Err("Azure is taking too long to change the disk.".into());
            }
            sleep(POLL).await;
            reply = self.send(Method::GET, url, None).await?;
        }
    }

    async fn until(&self, id: &str, what: &str, done: impl Fn(&Found) -> bool) -> Result<(), String> {
        let started = Instant::now();
        while !done(&self.get(id).await?.ok_or(GONE)?) {
            if started.elapsed() > WAIT {
                return Err(format!("Azure is taking too long to {what} the disk."));
            }
            sleep(POLL).await;
        }
        Ok(())
    }

    fn path(&self, name: &str) -> Result<String, String> {
        let group = self.group.as_ref().ok_or("Ask a server that's on Azure, so it knows where the disk is.")?;
        Ok(format!("{group}/providers/microsoft.compute/disks/{name}"))
    }
}

impl DiskCloud for AzureDisks {
    async fn named(&self, name: &str, _: &str) -> Result<Option<Found>, String> {
        self.get(&self.path(name)?).await
    }

    async fn get(&self, id: &str) -> Result<Option<Found>, String> {
        let Some(disk) = self.get_at(id, DISKS).await? else {
            return Ok(None);
        };
        let mut found = found(&disk).ok_or_else(odd)?;
        if let Some(on) = found.on.first() {
            found.slot = self.get_at(on, VERSION).await?.and_then(|machine| slot(&machine, id));
        }
        Ok(Some(found))
    }

    async fn create(&self, name: &str, zone: &str, size: u64) -> Result<Found, String> {
        let path = self.path(name)?;
        let (location, zone) = place(zone);
        let mut body = json!({
            "location": location,
            "sku": { "name": "StandardSSD_LRS" },
            "tags": { "innos": "disk" },
            "properties": { "creationData": { "createOption": "Empty" }, "diskSizeGB": size },
        });
        if let Some(zone) = zone {
            body["zones"] = json!([zone]);
        }
        self.change(Method::PUT, &path, DISKS, Some(body)).await?;
        let started = Instant::now();
        loop {
            match self.get_at(&path, DISKS).await? {
                Some(disk) if made(&disk) => return found(&disk).ok_or_else(odd),
                _ if started.elapsed() > WAIT => return Err("Azure is taking too long to make the disk.".into()),
                _ => sleep(POLL).await,
            }
        }
    }

    async fn attach(&self, id: &str, _: &str, machine: &str) -> Result<(), String> {
        let body = json!({ "dataDisksToAttach": [{ "diskId": id, "caching": "None", "deleteOption": "Detach" }] });
        self.change(Method::POST, &format!("{machine}/attachDetachDataDisks"), VERSION, Some(body)).await?;
        self.until(id, "attach", |now| now.on.contains(machine) && now.slot.is_some()).await
    }

    async fn detach(&self, id: &str, _: &str, machine: &str) -> Result<(), String> {
        let body = json!({ "dataDisksToDetach": [{ "diskId": id }] });
        self.change(Method::POST, &format!("{machine}/attachDetachDataDisks"), VERSION, Some(body)).await?;
        self.until(id, "detach", |now| !now.on.contains(machine)).await
    }

    async fn resize(&self, id: &str, _: &str, size: u64) -> Result<(), String> {
        let body = json!({ "properties": { "diskSizeGB": size } });
        self.change(Method::PATCH, id, DISKS, Some(body)).await?;
        self.until(id, "grow", |now| now.size >= size).await
    }

    async fn delete(&self, id: &str) -> Result<(), String> {
        match self.get_at(id, DISKS).await? {
            Some(_) => self.change(Method::DELETE, id, DISKS, None).await,
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GROUP: &str = "/subscriptions/s-1/resourcegroups/acme";

    #[test]
    fn reads_the_machine_it_runs_on() {
        let mut compute = json!({
            "location": "eastus",
            "zone": "2",
            "resourceId": "/subscriptions/S-1/resourceGroups/Acme/providers/Microsoft.Compute/virtualMachines/Nova",
        });
        let machine = machine_of(&compute).unwrap();
        assert_eq!((machine.zone.as_str(), place(&machine.zone)), ("eastus-2", ("eastus", Some("2"))));
        assert_eq!(group_of(&machine.id), Some(GROUP));
        compute["zone"] = json!("");
        assert_eq!(place(&machine_of(&compute).unwrap().zone), ("eastus", None));
        compute["resourceId"] = json!("/subscriptions/s/resourceGroups/a/providers/Microsoft.Compute/virtualMachineScaleSets/x/virtualMachines/0");
        assert!(machine_of(&compute).is_none());
        assert!(machine_of(&json!({})).is_none());
    }

    #[test]
    fn reads_where_a_disk_is_whatever_its_case() {
        let id = format!("{GROUP}/providers/Microsoft.Compute/disks/innos-a");
        let mut disk = json!({ "id": id, "properties": { "diskSizeGB": 10, "provisioningState": "Succeeded" } });
        assert!(made(&disk) && found(&disk).unwrap().on.is_empty());
        let nova = format!("{GROUP}/providers/Microsoft.Compute/virtualMachines/NOVA");
        disk["managedBy"] = json!(nova);
        disk["managedByExtended"] = json!([nova.to_uppercase()]);
        let now = found(&disk).unwrap();
        assert_eq!(now.on.iter().collect::<Vec<_>>(), [&nova.to_lowercase()]);
        let machine = json!({ "properties": { "storageProfile": { "dataDisks": [
            { "lun": 0, "managedDisk": { "id": "/other" } },
            { "lun": 3, "managedDisk": { "id": id.to_uppercase() } },
        ] } } });
        assert_eq!(slot(&machine, &now.id), Some(3));
        assert_eq!(slot(&json!({}), &now.id), None);
        assert!(found(&json!({ "error": {} })).is_none());
    }
}
