use aws_lc_rs::{digest, hmac};
use base64::{Engine, engine::general_purpose::STANDARD};
use hyper::Method;
use serde::{Deserialize, Serialize};

use super::{Keys, call, form};

pub(super) const VERSION: &str = "2016-11-15";
const DISK: u32 = 30;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Aws {
    pub region: String,
    pub size: String,
    pub image: Option<String>,
    pub subnet: Option<String>,
    #[serde(default)]
    pub security_groups: Vec<String>,
    pub key_name: Option<String>,
    pub disk: Option<u32>,
}

pub(crate) fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256(bytes: &[u8]) -> String {
    hex(digest::digest(&digest::SHA256, bytes).as_ref())
}

fn mac(key: &[u8], text: &str) -> Vec<u8> {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), text.as_bytes())
        .as_ref()
        .to_vec()
}

pub(crate) fn stamp(unix: u64) -> String {
    let days = (unix / 86_400) as i64;
    let seconds = unix % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

pub(crate) struct Signing<'a> {
    pub access: &'a str,
    pub secret: &'a str,
    pub region: &'a str,
    pub service: &'a str,
    pub at: &'a str,
}

impl Signing<'_> {
    pub fn authorization(
        &self,
        method: &str,
        path: &str,
        query: &str,
        headers: &[(&str, &str)],
        payload: &[u8],
    ) -> String {
        let mut headers: Vec<(String, String)> = headers
            .iter()
            .map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_owned()))
            .collect();
        headers.sort();
        let canonical_headers: String = headers.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
        let signed: Vec<&str> = headers.iter().map(|(k, _)| k.as_str()).collect();
        let signed = signed.join(";");
        let request = format!(
            "{method}\n{path}\n{query}\n{canonical_headers}\n{signed}\n{}",
            sha256(payload)
        );
        let date = &self.at[..8];
        let scope = format!("{date}/{}/{}/aws4_request", self.region, self.service);
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{}\n{scope}\n{}",
            self.at,
            sha256(request.as_bytes())
        );
        let key = [date, self.region, self.service, "aws4_request"]
            .iter()
            .fold(format!("AWS4{}", self.secret).into_bytes(), |key, part| {
                mac(&key, part)
            });
        format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed}, Signature={}",
            self.access,
            hex(&mac(&key, &to_sign))
        )
    }
}

pub(super) fn arm(size: &str) -> bool {
    let family = size.split('.').next().unwrap_or_default();
    let Some(at) = family.find(|c: char| c.is_ascii_digit()) else {
        return false;
    };
    family[at..]
        .trim_start_matches(|c: char| c.is_ascii_digit())
        .contains('g')
}

pub(crate) fn between<'a>(text: &'a str, tag: &str) -> Vec<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    text.split(&open)
        .skip(1)
        .filter_map(|rest| rest.split(&close).next())
        .collect()
}

fn size_in(found: &str) -> Option<(u64, u64)> {
    let gpus = between(found, "gpuInfo").first().copied().unwrap_or_default();
    let found = match gpus.is_empty() {
        true => found.to_owned(),
        false => found.replace(gpus, ""),
    };
    let number = |within: &str, tag: &str| {
        between(between(&found, within).first()?, tag).first()?.trim().parse().ok()
    };
    Some((number("memoryInfo", "sizeInMiB")?, number("vCpuInfo", "defaultVCpus")?))
}

impl Aws {
    pub fn launch(&self, name: &str, script: &str) -> Vec<(String, String)> {
        let image = self.image.clone().unwrap_or_else(|| {
            let arch = if arm(&self.size) { "arm64" } else { "amd64" };
            format!("resolve:ssm:/aws/service/debian/release/bookworm/latest/{arch}")
        });
        let mut params: Vec<(String, String)> = [
            ("Action", "RunInstances".to_owned()),
            ("Version", VERSION.to_owned()),
            ("ImageId", image),
            ("InstanceType", self.size.clone()),
            ("MinCount", "1".into()),
            ("MaxCount", "1".into()),
            ("UserData", STANDARD.encode(script)),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        for (n, kind) in ["instance", "volume"].iter().enumerate() {
            let spec = format!("TagSpecification.{}", n + 1);
            params.push((format!("{spec}.ResourceType"), (*kind).to_owned()));
            params.push((format!("{spec}.Tag.1.Key"), "Name".into()));
            params.push((format!("{spec}.Tag.1.Value"), name.to_owned()));
            params.push((format!("{spec}.Tag.2.Key"), "innos".into()));
            params.push((format!("{spec}.Tag.2.Value"), "autoscaled".into()));
        }
        let groups = |prefix: &str, params: &mut Vec<(String, String)>| {
            for (n, group) in self.security_groups.iter().enumerate() {
                params.push((format!("{prefix}SecurityGroupId.{}", n + 1), group.clone()));
            }
        };
        match &self.subnet {
            Some(subnet) => {
                params.push(("NetworkInterface.1.DeviceIndex".into(), "0".into()));
                params.push(("NetworkInterface.1.SubnetId".into(), subnet.clone()));
                params.push((
                    "NetworkInterface.1.AssociatePublicIpAddress".into(),
                    "true".into(),
                ));
                groups("NetworkInterface.1.", &mut params);
            }
            None => groups("", &mut params),
        }
        if let Some(key) = &self.key_name {
            params.push(("KeyName".into(), key.clone()));
        }
        let disk = self.disk.or(self.image.is_none().then_some(DISK));
        if let Some(disk) = disk {
            params.push(("BlockDeviceMapping.1.DeviceName".into(), "/dev/xvda".into()));
            params.push((
                "BlockDeviceMapping.1.Ebs.VolumeSize".into(),
                disk.to_string(),
            ));
            params.push((
                "BlockDeviceMapping.1.Ebs.DeleteOnTermination".into(),
                "true".into(),
            ));
        }
        params
    }

    pub(super) fn in_region(region: &str) -> Self {
        Self {
            region: region.to_owned(),
            size: String::new(),
            image: None,
            subnet: None,
            security_groups: Vec::new(),
            key_name: None,
            disk: None,
        }
    }

    pub(super) async fn ec2(&self, keys: &Keys, params: &[(String, String)]) -> Result<String, String> {
        let host = format!("ec2.{}.amazonaws.com", self.region);
        let pairs: Vec<(&str, &str)> = params
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let body = form(&pairs);
        let at = stamp(innos::now());
        let content_type = "application/x-www-form-urlencoded; charset=utf-8";
        let authorization = Signing {
            access: keys.get("AWS_ACCESS_KEY_ID")?,
            secret: keys.get("AWS_SECRET_ACCESS_KEY")?,
            region: &self.region,
            service: "ec2",
            at: &at,
        }
        .authorization(
            "POST",
            "/",
            "",
            &[
                ("content-type", content_type),
                ("host", &host),
                ("x-amz-date", &at),
            ],
            body.as_bytes(),
        );
        let reply = call(
            Method::POST,
            &format!("https://{host}/"),
            &[
                ("content-type", content_type.to_owned()),
                ("x-amz-date", at.clone()),
                ("authorization", authorization),
            ],
            body.into_bytes(),
        )
        .await?;
        let text = String::from_utf8_lossy(&reply.body).into_owned();
        if reply.status.is_success() {
            Ok(text)
        } else {
            Err(between(&text, "Message")
                .first()
                .map_or_else(|| reply.text(), |m| (*m).to_owned()))
        }
    }

    pub(super) async fn create(&self, keys: &Keys, name: &str, script: &str) -> Result<(), String> {
        self.ec2(keys, &self.launch(name, script)).await.map(drop)
    }

    pub(super) async fn megabytes(&self, keys: &Keys) -> Result<Option<(u64, u64)>, String> {
        let params = [
            ("Action", "DescribeInstanceTypes"),
            ("Version", VERSION),
            ("InstanceType.1", &self.size),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()));
        Ok(size_in(&self.ec2(keys, &params).await?))
    }

    pub(super) async fn delete(&self, keys: &Keys, name: &str) -> Result<(), String> {
        let mut params: Vec<(String, String)> = [
            ("Action", "DescribeInstances"),
            ("Version", VERSION),
            ("Filter.1.Name", "tag:Name"),
            ("Filter.1.Value.1", name),
            ("Filter.2.Name", "instance-state-name"),
            ("Filter.2.Value.1", "pending"),
            ("Filter.2.Value.2", "running"),
            ("Filter.2.Value.3", "stopping"),
            ("Filter.2.Value.4", "stopped"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        let found = self.ec2(keys, &params).await?;
        let mut ids: Vec<&str> = between(&found, "instanceId");
        ids.sort_unstable();
        ids.dedup();
        if ids.is_empty() {
            return Ok(());
        }
        params = vec![
            ("Action".into(), "TerminateInstances".into()),
            ("Version".into(), VERSION.into()),
        ];
        for (n, id) in ids.iter().enumerate() {
            params.push((format!("InstanceId.{}", n + 1), (*id).to_owned()));
        }
        self.ec2(keys, &params).await.map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_like_the_aws_example() {
        let at = "20150830T123600Z";
        let authorization = Signing {
            access: "AKIDEXAMPLE",
            secret: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
            region: "us-east-1",
            service: "iam",
            at,
        }
        .authorization(
            "GET",
            "/",
            "Action=ListUsers&Version=2010-05-08",
            &[
                (
                    "Content-Type",
                    "application/x-www-form-urlencoded; charset=utf-8",
                ),
                ("Host", "iam.amazonaws.com"),
                ("X-Amz-Date", at),
            ],
            b"",
        );
        assert_eq!(
            authorization,
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/iam/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=5d672d79c15b13162d9279b0855cfba6789a8edb4c82c400e06b5924a6f2b5d7"
        );
    }

    #[test]
    fn reads_the_size_of_an_instance_type() {
        let found = "<item><gpuInfo><gpus><item><memoryInfo><sizeInMiB>24576</sizeInMiB></memoryInfo></item></gpus></gpuInfo>\
                     <memoryInfo><sizeInMiB>16384</sizeInMiB></memoryInfo><vCpuInfo><defaultVCpus>4</defaultVCpus></vCpuInfo></item>";
        assert_eq!(size_in(found), Some((16384, 4)));
        assert_eq!(size_in("<item></item>"), None);
    }

    #[test]
    fn stamps_utc_times() {
        assert_eq!(stamp(1_440_938_160), "20150830T123600Z");
        assert_eq!(stamp(951_782_400), "20000229T000000Z");
    }

    #[test]
    fn picks_arm_images_for_graviton_sizes() {
        assert!(arm("t4g.small"));
        assert!(arm("c7gn.large"));
        assert!(arm("g5g.xlarge"));
        assert!(!arm("g5.xlarge"));
        assert!(!arm("m7i-flex.large"));
        assert!(!arm("t3.micro"));
    }

    #[test]
    fn launches_debian_with_the_startup_script_in_a_subnet() {
        let aws = Aws {
            region: "us-east-1".into(),
            size: "t4g.medium".into(),
            image: None,
            subnet: Some("subnet-1".into()),
            security_groups: vec!["sg-1".into(), "sg-2".into()],
            key_name: None,
            disk: None,
        };
        let params: std::collections::BTreeMap<String, String> =
            aws.launch("innos-abc", "#!/bin/sh").into_iter().collect();
        assert_eq!(
            params["ImageId"],
            "resolve:ssm:/aws/service/debian/release/bookworm/latest/arm64"
        );
        assert_eq!(params["UserData"], "IyEvYmluL3No");
        assert_eq!(params["NetworkInterface.1.SecurityGroupId.2"], "sg-2");
        assert_eq!(params["TagSpecification.1.Tag.1.Value"], "innos-abc");
        assert_eq!(params["BlockDeviceMapping.1.Ebs.VolumeSize"], "30");
        assert!(!params.contains_key("SecurityGroupId.1"));
    }

    #[test]
    fn finds_instance_ids_in_replies() {
        let reply = "<a><instanceId>i-1</instanceId><b><instanceId>i-2</instanceId></b></a>";
        assert_eq!(between(reply, "instanceId"), ["i-1", "i-2"]);
    }
}
