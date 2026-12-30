use std::time::Duration;

use http_body_util::{BodyExt, Full, Limited};
use hyper::{Method, Request, StatusCode, body::Bytes};

use crate::autoscale::aws::{Signing, encode, stamp};

const LIMIT: usize = 64 * 1024 * 1024;
const LOCKED: &str = "ObjectLockedByBucketPolicy";
const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

#[derive(Clone, Debug)]
pub struct Bucket {
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub path_style: bool,
    pub access: String,
    pub secret: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Listed {
    pub key: String,
    pub size: u64,
    pub modified: u64,
}

fn sha256(bytes: &[u8]) -> String {
    aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, bytes)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn between<'a>(text: &'a str, tag: &str) -> Vec<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    text.split(&open)
        .skip(1)
        .filter_map(|rest| rest.split(&close).next())
        .collect()
}

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

pub fn parse_time(text: &str) -> Option<u64> {
    let digits: Vec<u64> = text
        .split(|c: char| !c.is_ascii_digit())
        .filter(|p| !p.is_empty())
        .take(6)
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    let [year, month, day, hour, minute, second] = digits[..] else {
        return None;
    };
    let (y, m) = if month <= 2 {
        (year as i64 - 1, month + 9)
    } else {
        (year as i64, month - 3)
    };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * m as i64 + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days as u64 * 86_400 + hour * 3600 + minute * 60 + second)
}

pub fn parse_list(text: &str) -> (Vec<Listed>, Option<String>) {
    let listed = between(text, "Contents")
        .into_iter()
        .filter_map(|item| {
            Some(Listed {
                key: unescape(between(item, "Key").first()?),
                size: between(item, "Size").first()?.parse().ok()?,
                modified: parse_time(between(item, "LastModified").first()?)?,
            })
        })
        .collect();
    let more = between(text, "IsTruncated").first() == Some(&"true");
    let next = more
        .then(|| {
            between(text, "NextContinuationToken")
                .first()
                .map(|t| unescape(t))
        })
        .flatten();
    (listed, next)
}

impl Bucket {
    fn base(&self) -> Result<(String, String), String> {
        let endpoint = self.endpoint.trim_end_matches('/');
        let (scheme, host) = endpoint
            .split_once("://")
            .ok_or("The endpoint needs to start with https://")?;
        if host.is_empty() || host.contains('/') {
            return Err(
                "The endpoint should be just the address, like https://s3.example.com".into(),
            );
        }
        Ok((scheme.to_owned(), host.to_owned()))
    }

    fn address(&self, key: &str) -> Result<(String, String, String), String> {
        let (scheme, host) = self.base()?;
        let key: Vec<String> = key.split('/').map(encode).collect();
        let key = key.join("/");
        Ok(if self.path_style {
            let path = format!("/{}/{key}", encode(&self.bucket));
            (format!("{scheme}://{host}{path}"), host, path)
        } else {
            let host = format!("{}.{host}", self.bucket);
            let path = format!("/{key}");
            (format!("{scheme}://{host}{path}"), host, path)
        })
    }

    async fn send(
        &self,
        method: Method,
        key: &str,
        query: &[(&str, &str)],
        body: Vec<u8>,
    ) -> Result<(StatusCode, Bytes), String> {
        let (url, host, path) = self.address(key)?;
        let mut pairs: Vec<(String, String)> =
            query.iter().map(|(k, v)| (encode(k), encode(v))).collect();
        pairs.sort();
        let query: Vec<String> = pairs.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let query = query.join("&");
        let at = stamp(innos::now());
        let hash = if body.is_empty() {
            EMPTY.to_owned()
        } else {
            sha256(&body)
        };
        let headers = [
            ("host", host.as_str()),
            ("x-amz-content-sha256", hash.as_str()),
            ("x-amz-date", at.as_str()),
        ];
        let authorization = Signing {
            access: &self.access,
            secret: &self.secret,
            region: &self.region,
            service: "s3",
            at: &at,
        }
        .authorization(method.as_str(), &path, &query, &headers, &body);
        let url = if query.is_empty() {
            url
        } else {
            format!("{url}?{query}")
        };
        let request = Request::builder()
            .method(method)
            .uri(&url)
            .header("x-amz-content-sha256", &hash)
            .header("x-amz-date", &at)
            .header("authorization", authorization)
            .body(Full::new(Bytes::from(body)))
            .map_err(|e| e.to_string())?;
        let http = innos::cloud::http_client(None)?;
        let response = tokio::time::timeout(Duration::from_secs(300), http.request(request))
            .await
            .map_err(|_| format!("{host} didn't answer in time."))?
            .map_err(|e| format!("Couldn't reach {host}: {e}"))?;
        let status = response.status();
        let body = Limited::new(response.into_body(), LIMIT)
            .collect()
            .await
            .map_err(|e| e.to_string())?
            .to_bytes();
        Ok((status, body))
    }

    fn problem(status: StatusCode, body: &[u8]) -> String {
        let text = String::from_utf8_lossy(body);
        let code = between(&text, "Code").first().map(|c| c.to_string());
        let message = between(&text, "Message").first().map(|m| unescape(m));
        match (code.as_deref(), message) {
            (Some("AccessDenied" | "InvalidAccessKeyId" | "SignatureDoesNotMatch"), _) => {
                "The bucket refused the access keys.".into()
            }
            (Some("NoSuchBucket"), _) => "That bucket doesn't exist.".into(),
            (_, Some(message)) => format!("The bucket said: {message}"),
            _ => format!("The bucket answered {status}."),
        }
    }

    fn locked(status: StatusCode, body: &[u8]) -> bool {
        status == StatusCode::CONFLICT
            && between(&String::from_utf8_lossy(body), "Code").contains(&LOCKED)
    }

    /// Whether it was written. A lock rule on the bucket keeps what's already there.
    pub async fn put(&self, key: &str, body: Vec<u8>) -> Result<bool, String> {
        let (status, reply) = self.send(Method::PUT, key, &[], body).await?;
        if status.is_success() {
            Ok(true)
        } else if Self::locked(status, &reply) {
            Ok(false)
        } else {
            Err(Self::problem(status, &reply))
        }
    }

    pub async fn get(&self, key: &str) -> Result<Option<Vec<u8>>, String> {
        let (status, reply) = self.send(Method::GET, key, &[], Vec::new()).await?;
        match status {
            s if s.is_success() => Ok(Some(reply.to_vec())),
            StatusCode::NOT_FOUND => Ok(None),
            s => Err(Self::problem(s, &reply)),
        }
    }

    pub async fn has(&self, key: &str) -> Result<bool, String> {
        let (status, reply) = self.send(Method::HEAD, key, &[], Vec::new()).await?;
        match status {
            s if s.is_success() => Ok(true),
            StatusCode::NOT_FOUND => Ok(false),
            s => Err(Self::problem(s, &reply)),
        }
    }

    /// Whether it's gone. A lock rule on the bucket can keep it for longer.
    pub async fn delete(&self, key: &str) -> Result<bool, String> {
        let (status, reply) = self.send(Method::DELETE, key, &[], Vec::new()).await?;
        if status.is_success() || status == StatusCode::NOT_FOUND {
            Ok(true)
        } else if Self::locked(status, &reply) {
            Ok(false)
        } else {
            Err(Self::problem(status, &reply))
        }
    }

    pub async fn list(&self, prefix: &str) -> Result<Vec<Listed>, String> {
        let mut all = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut query = vec![("list-type", "2"), ("prefix", prefix)];
            if let Some(token) = &token {
                query.push(("continuation-token", token));
            }
            let (status, reply) = self.send(Method::GET, "", &query, Vec::new()).await?;
            if !status.is_success() {
                return Err(Self::problem(status, &reply));
            }
            let (listed, next) = parse_list(&String::from_utf8_lossy(&reply));
            all.extend(listed);
            match next {
                Some(next) => token = Some(next),
                None => return Ok(all),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bucket(path_style: bool) -> Bucket {
        Bucket {
            endpoint: "https://s3.example.com/".into(),
            region: "auto".into(),
            bucket: "backups".into(),
            path_style,
            access: "a".into(),
            secret: "b".into(),
        }
    }

    #[test]
    fn addresses_objects_both_ways() {
        let (url, host, path) = bucket(true).address("innos/chunks/ab").unwrap();
        assert_eq!(url, "https://s3.example.com/backups/innos/chunks/ab");
        assert_eq!(host, "s3.example.com");
        assert_eq!(path, "/backups/innos/chunks/ab");
        let (url, host, path) = bucket(false).address("innos/key").unwrap();
        assert_eq!(url, "https://backups.s3.example.com/innos/key");
        assert_eq!(host, "backups.s3.example.com");
        assert_eq!(path, "/innos/key");
        let (url, _, path) = bucket(true).address("").unwrap();
        assert_eq!(url, "https://s3.example.com/backups/");
        assert_eq!(path, "/backups/");
        assert!(
            Bucket {
                endpoint: "s3.example.com".into(),
                ..bucket(true)
            }
            .address("x")
            .is_err()
        );
    }

    #[test]
    fn reads_listings() {
        let xml = "<ListBucketResult><IsTruncated>true</IsTruncated>\
            <Contents><Key>innos/chunks/a&amp;b</Key><LastModified>2026-12-12T10:20:30.000Z</LastModified><Size>42</Size></Contents>\
            <Contents><Key>innos/key</Key><LastModified>1970-01-02T00:00:01Z</LastModified><Size>7</Size></Contents>\
            <NextContinuationToken>abc==</NextContinuationToken></ListBucketResult>";
        let (listed, next) = parse_list(xml);
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].key, "innos/chunks/a&b");
        assert_eq!(listed[0].size, 42);
        assert_eq!(listed[1].modified, 86_401);
        assert_eq!(parse_time("2026-12-12T10:20:30.000Z"), Some(1_797_070_830));
        assert_eq!(next.as_deref(), Some("abc=="));
        let (_, none) = parse_list("<IsTruncated>false</IsTruncated>");
        assert_eq!(none, None);
    }
}
