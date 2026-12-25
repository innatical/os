use std::{collections::BTreeSet, time::Duration};

use hyper::Method;
use tokio::time::{Instant, sleep};

use super::{
    Keys,
    aws::{Aws, VERSION, between},
    call,
};
use crate::{
    deploy::disks::{AWS, DiskCloud, Found, Machine},
    node::Hosted,
};

const METADATA: &str = "http://169.254.169.254/latest";
const POLL: Duration = Duration::from_secs(3);
const WAIT: Duration = Duration::from_secs(5 * 60);
const BEFORE_FORCE: Duration = Duration::from_secs(60);
const NAMES: std::ops::RangeInclusive<char> = 'f'..='p';

pub struct AwsDisks {
    keys: Keys,
}

pub async fn machine() -> Option<Machine> {
    let lasts = [("x-aws-ec2-metadata-token-ttl-seconds", "60".to_owned())];
    let token = call(Method::PUT, &format!("{METADATA}/api/token"), &lasts, Vec::new()).await.ok()?;
    let token = [("x-aws-ec2-metadata-token", String::from_utf8(token.body).ok()?)];
    let url = format!("{METADATA}/dynamic/instance-identity/document");
    let found = call(Method::GET, &url, &token, Vec::new()).await.ok()?.json();
    Some(Machine {
        cloud: AWS.into(),
        id: found["instanceId"].as_str()?.to_owned(),
        zone: found["availabilityZone"].as_str()?.to_owned(),
        slots: None,
    })
}

fn region(zone: &str) -> String {
    let mut parts = Vec::new();
    for part in zone.split('-') {
        if part.starts_with(|c: char| c.is_ascii_digit()) {
            parts.push(part.trim_end_matches(|c: char| c.is_ascii_alphabetic()));
            break;
        }
        parts.push(part);
    }
    parts.join("-")
}

#[derive(Debug, PartialEq)]
struct Volume {
    found: Found,
    state: String,
    settled: bool,
}

fn volumes(region: &str, reply: &str) -> Option<Vec<Volume>> {
    let set = between(reply, "volumeSet").first().copied().unwrap_or_default();
    let mut out: Vec<Volume> = Vec::new();
    for (n, piece) in set.split("<attachmentSet").enumerate() {
        let (attached, rest) = match n {
            0 => ("", piece),
            _ => piece.split_once("</attachmentSet>").unwrap_or(("", piece)),
        };
        if let Some(last) = out.last_mut() {
            let states = between(attached, "status");
            let machines = between(attached, "instanceId");
            last.settled = states.iter().all(|s| *s == "attached");
            last.found.on = machines
                .iter()
                .zip(&states)
                .filter(|(_, state)| **state != "detached")
                .map(|(machine, _)| (*machine).to_owned())
                .collect();
        }
        let Some(id) = between(rest, "volumeId").first().copied() else {
            continue;
        };
        out.push(Volume {
            state: between(rest, "status").first()?.to_string(),
            settled: true,
            found: Found {
                id: format!("{region}/{id}"),
                size: between(rest, "size").first()?.parse().ok()?,
                on: BTreeSet::new(),
                device: Some(format!(
                    "/dev/disk/by-id/nvme-Amazon_Elastic_Block_Store_{}",
                    id.replace('-', "")
                )),
                slot: None,
            },
        });
    }
    Some(out)
}

fn params(action: &str, more: &[(&str, &str)]) -> Vec<(String, String)> {
    [("Action", action), ("Version", VERSION)]
        .iter()
        .chain(more)
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn parts(id: &str) -> Result<(&str, &str), String> {
    id.split_once('/').ok_or_else(|| format!("{id} isn't an EBS volume."))
}

fn gone() -> String {
    "AWS doesn't have the disk any more.".into()
}

impl AwsDisks {
    pub async fn open(server: &Hosted) -> Result<Self, String> {
        let keys = super::disk_keys(server, &["AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY"]).await?;
        Ok(Self { keys })
    }

    async fn ask(&self, region: &str, action: &str, more: &[(&str, &str)]) -> Result<String, String> {
        Aws::in_region(region)
            .ec2(&self.keys, &params(action, more))
            .await
            .map_err(|text| format!("AWS said: {text}"))
    }

    async fn look(&self, region: &str, filters: &[(&str, &str)]) -> Result<Option<Volume>, String> {
        let reply = self.ask(region, "DescribeVolumes", filters).await?;
        let mut found = volumes(region, &reply).ok_or("AWS's answer made no sense.")?;
        found.retain(|v| !matches!(v.state.as_str(), "deleting" | "deleted"));
        match found.len() {
            0 | 1 => Ok(found.pop()),
            _ => Err("AWS has more than one disk with the same name.".into()),
        }
    }

    async fn volume(&self, id: &str) -> Result<Option<Volume>, String> {
        let (region, volume) = parts(id)?;
        self.look(region, &[("Filter.1.Name", "volume-id"), ("Filter.1.Value.1", volume)]).await
    }

    async fn until(
        &self,
        id: &str,
        within: Duration,
        done: impl Fn(&Volume) -> bool + Send + Sync,
    ) -> Result<Option<Volume>, String> {
        let started = Instant::now();
        loop {
            let now = self.volume(id).await?;
            match now {
                Some(volume) if done(&volume) => return Ok(Some(volume)),
                _ if started.elapsed() > within => return Ok(None),
                _ => sleep(POLL).await,
            }
        }
    }

    async fn free_name(&self, region: &str, machine: &str) -> Result<String, String> {
        let reply = self.ask(region, "DescribeInstances", &[("InstanceId.1", machine)]).await?;
        let used = between(&reply, "deviceName");
        NAMES
            .map(|letter| format!("/dev/sd{letter}"))
            .find(|name| !used.iter().any(|u| u.starts_with(name.as_str())))
            .ok_or_else(|| format!("{machine} can't take another disk."))
    }
}

const SLOW: &str = "AWS is taking too long to change the disk.";

impl DiskCloud for AwsDisks {
    async fn named(&self, name: &str, zone: &str) -> Result<Option<Found>, String> {
        let filters = [
            ("Filter.1.Name", "tag:Name"),
            ("Filter.1.Value.1", name),
            ("Filter.2.Name", "availability-zone"),
            ("Filter.2.Value.1", zone),
        ];
        Ok(self.look(&region(zone), &filters).await?.map(|v| v.found))
    }

    async fn get(&self, id: &str) -> Result<Option<Found>, String> {
        Ok(self.volume(id).await?.map(|v| v.found))
    }

    async fn create(&self, name: &str, zone: &str, size: u64) -> Result<Found, String> {
        let region = region(zone);
        let size = size.to_string();
        let more = [
            ("AvailabilityZone", zone),
            ("Size", size.as_str()),
            ("VolumeType", "gp3"),
            ("Encrypted", "true"),
            ("ClientToken", name),
            ("TagSpecification.1.ResourceType", "volume"),
            ("TagSpecification.1.Tag.1.Key", "Name"),
            ("TagSpecification.1.Tag.1.Value", name),
            ("TagSpecification.1.Tag.2.Key", "innos"),
            ("TagSpecification.1.Tag.2.Value", "disk"),
        ];
        let made = self.ask(&region, "CreateVolume", &more).await?;
        let id = between(&made, "volumeId").first().map(|id| format!("{region}/{id}"));
        let id = id.ok_or("AWS's answer made no sense.")?;
        let ready = self.until(&id, WAIT, |v| v.state != "creating").await?;
        ready.map(|v| v.found).ok_or_else(|| SLOW.into())
    }

    async fn attach(&self, id: &str, _: &str, machine: &str) -> Result<(), String> {
        let (region, volume) = parts(id)?;
        let now = self.volume(id).await?.ok_or_else(gone)?;
        if !now.found.on.contains(machine) {
            let device = self.free_name(region, machine).await?;
            let more = [("VolumeId", volume), ("InstanceId", machine), ("Device", device.as_str())];
            self.ask(region, "AttachVolume", &more).await?;
        }
        let done = self.until(id, WAIT, |v| v.settled && v.found.on.contains(machine)).await?;
        done.map(drop).ok_or_else(|| SLOW.into())
    }

    // A server that stopped answering never lets go by itself, so AWS has to be told twice.
    async fn detach(&self, id: &str, _: &str, machine: &str) -> Result<(), String> {
        let (region, volume) = parts(id)?;
        let away = |v: &Volume| !v.found.on.contains(machine);
        for (force, wait) in [("false", BEFORE_FORCE), ("true", WAIT)] {
            if away(&self.volume(id).await?.ok_or_else(gone)?) {
                return Ok(());
            }
            let more = [("VolumeId", volume), ("InstanceId", machine), ("Force", force)];
            if let Err(problem) = self.ask(region, "DetachVolume", &more).await
                && force == "true"
            {
                return Err(problem);
            }
            if self.until(id, wait, away).await?.is_some() {
                return Ok(());
            }
        }
        Err(SLOW.into())
    }

    async fn resize(&self, id: &str, _: &str, size: u64) -> Result<(), String> {
        let (region, volume) = parts(id)?;
        let wanted = size.to_string();
        self.ask(region, "ModifyVolume", &[("VolumeId", volume), ("Size", wanted.as_str())]).await?;
        let done = self.until(id, WAIT, |v| v.found.size >= size).await?;
        done.map(drop).ok_or_else(|| SLOW.into())
    }

    async fn delete(&self, id: &str) -> Result<(), String> {
        let (region, volume) = parts(id)?;
        if self.volume(id).await?.is_none() {
            return Ok(());
        }
        self.ask(region, "DeleteVolume", &[("VolumeId", volume)]).await.map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_region_of_a_zone() {
        for (zone, wanted) in [
            ("us-east-1a", "us-east-1"),
            ("ap-southeast-2c", "ap-southeast-2"),
            ("us-gov-west-1b", "us-gov-west-1"),
            ("us-west-2-lax-1a", "us-west-2"),
        ] {
            assert_eq!(region(zone), wanted);
        }
    }

    #[test]
    fn reads_volumes_and_what_they_are_attached_to() {
        let volume = |attached: &str, status: &str| {
            format!(
                "<DescribeVolumesResponse><volumeSet><item><volumeId>vol-0ab</volumeId><size>10</size>\
                 <availabilityZone>us-east-1a</availabilityZone><status>{status}</status>{attached}\
                 <tagSet><item><key>Name</key><value>innos-a</value></item></tagSet></item></volumeSet></DescribeVolumesResponse>"
            )
        };
        let attachment = |status: &str| {
            format!(
                "<attachmentSet><item><volumeId>vol-0ab</volumeId><instanceId>i-1</instanceId>\
                 <device>/dev/sdf</device><status>{status}</status></item></attachmentSet>"
            )
        };
        let read = |text: &str| volumes("us-east-1", text).unwrap().pop();
        let on = read(&volume(&attachment("attached"), "in-use")).unwrap();
        assert_eq!((on.found.id.as_str(), on.found.size), ("us-east-1/vol-0ab", 10));
        assert!(on.settled && on.found.on.contains("i-1"));
        assert_eq!(
            on.found.device.as_deref(),
            Some("/dev/disk/by-id/nvme-Amazon_Elastic_Block_Store_vol0ab")
        );
        let leaving = read(&volume(&attachment("detaching"), "in-use")).unwrap();
        assert!(!leaving.settled && leaving.found.on.contains("i-1"), "it isn't free until AWS says so");
        let free = read(&volume("<attachmentSet/>", "available")).unwrap();
        assert!(free.found.on.is_empty() && free.state == "available");
        assert_eq!(read("<DescribeVolumesResponse><volumeSet/></DescribeVolumesResponse>"), None);
    }
}
