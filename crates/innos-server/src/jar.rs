//! Services' cookies stay on the server, tied to the visit, so nothing else under the domain can read or plant them.

use std::sync::LazyLock;

use aws_lc_rs::digest;
use axum::{
    body::Body,
    http::{HeaderMap, HeaderName, HeaderValue, Response, header},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use jiff::{Timestamp, fmt::rfc2822::DateTimeParser};

use crate::{gate, inject};
use innos::{error::Result, store::Store};

pub const SHOWN: &str = "__Host-innos_js_";
const SHIM: &str = include_str!("jar.js");
static TAG: LazyLock<String> = LazyLock::new(|| format!("<script>{SHIM}</script>"));
static HASH: LazyLock<String> = LazyLock::new(|| {
    let hash = digest::digest(&digest::SHA256, SHIM.as_bytes());
    format!("'sha256-{}'", STANDARD.encode(hash.as_ref()))
});
const MAX_COOKIES: i64 = 64;
const MAX_SIZE: usize = 4096;

#[derive(Debug, PartialEq)]
struct Cookie<'a> {
    name: &'a str,
    value: &'a str,
    path: String,
    hidden: bool,
    expires_at: Option<i64>,
}

fn now() -> i64 {
    Timestamp::now().as_second()
}

fn default_path(request: &str) -> String {
    match request.rfind('/') {
        None | Some(0) => "/".into(),
        Some(end) => request[..end].into(),
    }
}

fn path_matches(request: &str, cookie: &str) -> bool {
    request == cookie
        || request
            .strip_prefix(cookie)
            .is_some_and(|rest| cookie.ends_with('/') || rest.starts_with('/'))
}

fn expiry(text: &str) -> Option<i64> {
    let parser = DateTimeParser::new();
    parser
        .parse_timestamp(text)
        .or_else(|_| parser.parse_timestamp(text.replace('-', " ")))
        .ok()
        .map(|at| at.as_second())
}

fn parse<'a>(line: &'a str, request_path: &str, now: i64) -> Option<Cookie<'a>> {
    let mut parts = line.split(';');
    let (name, value) = parts.next()?.split_once('=')?;
    let (name, value) = (name.trim(), value.trim());
    if name.is_empty() || name.starts_with(gate::OURS) {
        return None;
    }
    let mut cookie = Cookie {
        name,
        value,
        path: default_path(request_path),
        hidden: false,
        expires_at: None,
    };
    let mut max_age = None;
    for part in parts {
        let (key, value) = part.split_once('=').unwrap_or((part, ""));
        let (key, value) = (key.trim().to_ascii_lowercase(), value.trim());
        match key.as_str() {
            "httponly" => cookie.hidden = true,
            "path" if value.starts_with('/') => cookie.path = value.into(),
            "max-age" => max_age = value.parse::<i64>().ok(),
            "expires" => cookie.expires_at = cookie.expires_at.or(expiry(value)),
            _ => {}
        }
    }
    if let Some(age) = max_age {
        cookie.expires_at = Some(now.saturating_add(age));
    }
    Some(cookie)
}

fn gone(cookie: &Cookie, now: i64) -> bool {
    cookie.expires_at.is_some_and(|at| at <= now)
}

fn shown(cookie: &Cookie, now: i64) -> String {
    let mut line = format!(
        "{SHOWN}{}={}; Path=/; Secure; SameSite=Lax",
        cookie.name, cookie.value
    );
    if let Some(at) = cookie.expires_at {
        line.push_str(&format!("; Max-Age={}", (at - now).max(0)));
    }
    line
}

pub async fn send(store: &Store, visit: &[u8], headers: &mut HeaderMap, path: &str) -> Result<()> {
    let held: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT name, value, path FROM service_cookies
         WHERE visit_hash = $1 AND (expires_at IS NULL OR expires_at > $2)
         ORDER BY length(path) DESC",
    )
    .bind(visit)
    .bind(now())
    .fetch_all(&store.pool())
    .await?;
    let mut pairs: Vec<String> = held
        .iter()
        .filter(|(_, _, at)| path_matches(path, at))
        .map(|(name, value, _)| format!("{name}={value}"))
        .collect();
    pairs.extend(
        gate::cookies(headers)
            .filter_map(|(name, value)| Some(format!("{}={value}", name.strip_prefix(SHOWN)?))),
    );
    headers.remove(header::COOKIE);
    if !pairs.is_empty()
        && let Ok(value) = HeaderValue::from_str(&pairs.join("; "))
    {
        headers.insert(header::COOKIE, value);
    }
    Ok(())
}

pub async fn keep(store: &Store, visit: &[u8], headers: &mut HeaderMap, path: &str) -> Result<()> {
    if !headers.contains_key(header::SET_COOKIE) {
        return Ok(());
    }
    let lines: Vec<String> = headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok().map(str::to_owned))
        .collect();
    headers.remove(header::SET_COOKIE);
    let now = now();
    let pool = store.pool();
    for line in &lines {
        let Some(cookie) = parse(line, path, now) else {
            continue;
        };
        if line.len() > MAX_SIZE {
            continue;
        }
        if !cookie.hidden {
            if let Ok(value) = HeaderValue::from_str(&shown(&cookie, now)) {
                headers.append(header::SET_COOKIE, value);
            }
            continue;
        }
        if gone(&cookie, now) {
            sqlx::query(
                "DELETE FROM service_cookies WHERE visit_hash = $1 AND name = $2 AND path = $3",
            )
            .bind(visit)
            .bind(cookie.name)
            .bind(&cookie.path)
            .execute(&pool)
            .await?;
            continue;
        }
        sqlx::query(
            "INSERT INTO service_cookies (visit_hash, name, path, value, expires_at)
             SELECT $1, $2, $3, $4, $5
             WHERE (SELECT count(*) FROM service_cookies WHERE visit_hash = $1) < $6
                OR EXISTS (SELECT 1 FROM service_cookies
                           WHERE visit_hash = $1 AND name = $2 AND path = $3)
             ON CONFLICT (visit_hash, name, path) DO UPDATE
                SET value = excluded.value, expires_at = excluded.expires_at",
        )
        .bind(visit)
        .bind(cookie.name)
        .bind(&cookie.path)
        .bind(cookie.value)
        .bind(cookie.expires_at)
        .bind(MAX_COOKIES)
        .execute(&pool)
        .await?;
    }
    Ok(())
}

/// Direct replies can't set cookies, so the page sets these through the shim.
const FOR_PAGE: HeaderName = HeaderName::from_static("innos-direct-cookies");

/// Cookies a page read through the shim, named as the browser holds them.
pub fn from_page(headers: &HeaderMap) -> String {
    gate::cookies(headers)
        .map(|(name, value)| format!("; {SHOWN}{name}={value}"))
        .collect()
}

pub fn for_page(headers: &mut HeaderMap) {
    let lines: Vec<HeaderValue> = headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|line| line.as_bytes().strip_prefix(SHOWN.as_bytes()))
        .filter_map(|line| HeaderValue::from_bytes(line).ok())
        .collect();
    headers.remove(header::SET_COOKIE);
    headers.remove(FOR_PAGE);
    for line in lines {
        headers.append(FOR_PAGE, line);
    }
}

fn allowing_shim(policy: &str, hash: &str) -> String {
    let mut directives: Vec<&str> = policy
        .split(';')
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .collect();
    let name = |d: &str| {
        d.split_whitespace()
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase()
    };
    let Some(at) = ["script-src-elem", "script-src", "default-src"]
        .iter()
        .find_map(|wanted| directives.iter().position(|d| name(d) == *wanted))
    else {
        return policy.to_owned();
    };
    let mut words = directives[at].split_whitespace();
    let directive = words.next().unwrap_or_default();
    let sources: Vec<&str> = words.collect();
    let lower: Vec<String> = sources.iter().map(|s| s.to_ascii_lowercase()).collect();
    let pinned = lower
        .iter()
        .any(|s| s.starts_with("'nonce-") || s.starts_with("'sha") || s == "'strict-dynamic'");
    if lower.iter().any(|s| s == "'unsafe-inline'") && !pinned {
        return policy.to_owned();
    }
    let kept = sources
        .iter()
        .zip(&lower)
        .filter(|(_, lower)| *lower != "'none'")
        .map(|(source, _)| *source);
    let patched = std::iter::once(directive)
        .chain(kept)
        .chain([hash])
        .collect::<Vec<_>>()
        .join(" ");
    directives[at] = &patched;
    directives.join("; ")
}

pub async fn shim(mut response: Response<Body>) -> Response<Body> {
    let policies: Vec<HeaderValue> = response
        .headers()
        .get_all(header::CONTENT_SECURITY_POLICY)
        .iter()
        .map(|value| match value.to_str() {
            Ok(text) => HeaderValue::from_str(&allowing_shim(text, &HASH)).unwrap_or(value.clone()),
            Err(_) => value.clone(),
        })
        .collect();
    let headers = response.headers_mut();
    headers.remove(header::CONTENT_SECURITY_POLICY);
    for policy in policies {
        headers.append(header::CONTENT_SECURITY_POLICY, policy);
    }
    inject::with_scripts(response, &TAG).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lets_the_shim_past_policies_without_loosening_them() {
        let hash = "'sha256-x'";
        assert_eq!(
            allowing_shim("default-src 'self'; img-src *", hash),
            "default-src 'self' 'sha256-x'; img-src *"
        );
        assert_eq!(
            allowing_shim("default-src 'none'; script-src 'self' 'nonce-a'", hash),
            "default-src 'none'; script-src 'self' 'nonce-a' 'sha256-x'"
        );
        assert_eq!(
            allowing_shim("script-src 'none'; script-src-elem 'none'", hash),
            "script-src 'none'; script-src-elem 'sha256-x'"
        );
        assert_eq!(
            allowing_shim("script-src 'self' 'unsafe-inline'", hash),
            "script-src 'self' 'unsafe-inline'"
        );
        assert_eq!(
            allowing_shim(
                "script-src 'unsafe-inline' 'strict-dynamic' 'nonce-a'",
                hash
            ),
            "script-src 'unsafe-inline' 'strict-dynamic' 'nonce-a' 'sha256-x'"
        );
        assert_eq!(allowing_shim("img-src *", hash), "img-src *");
    }

    #[test]
    fn reads_what_services_set() {
        let cookie = parse(
            "sid=abc; Path=/web; HttpOnly; Max-Age=60; Domain=innatical.cloud",
            "/x/y",
            100,
        );
        assert_eq!(
            cookie,
            Some(Cookie {
                name: "sid",
                value: "abc",
                path: "/web".into(),
                hidden: true,
                expires_at: Some(160),
            })
        );
        let plain = parse(
            "theme=dark; Expires=Wed, 21-Oct-2015 07:28:00 GMT",
            "/a/b",
            0,
        )
        .unwrap();
        assert_eq!(plain.path, "/a");
        assert!(!plain.hidden);
        assert_eq!(plain.expires_at, Some(1_445_412_480));
        assert!(gone(
            &parse("sid=; Max-Age=0; HttpOnly", "/", 5).unwrap(),
            5
        ));
        assert_eq!(parse("__Host-innos_visit=x", "/", 0), None);
        assert_eq!(parse("novalue", "/", 0), None);
    }

    #[test]
    fn matches_paths_like_browsers() {
        assert!(path_matches("/web", "/"));
        assert!(path_matches("/web/a", "/web"));
        assert!(path_matches("/web/a", "/web/"));
        assert!(!path_matches("/website", "/web"));
        assert!(!path_matches("/", "/web"));
    }

    #[test]
    fn pages_carry_cookies_for_direct_connections() {
        let mut headers = HeaderMap::new();
        let sent = "theme=dark; csrftoken=t";
        headers.insert(header::COOKIE, HeaderValue::from_static(sent));
        assert_eq!(
            from_page(&headers),
            "; __Host-innos_js_theme=dark; __Host-innos_js_csrftoken=t"
        );
        for line in ["__Host-innos_js_a=1; Max-Age=5", "__Host-innos_js_b=2", "sid=x"] {
            headers.append(header::SET_COOKIE, HeaderValue::from_static(line));
        }
        for_page(&mut headers);
        assert!(!headers.contains_key(header::SET_COOKIE));
        let told: Vec<_> = headers.get_all(FOR_PAGE).iter().collect();
        assert_eq!(told, ["a=1; Max-Age=5", "b=2"]);
    }

    #[test]
    fn shows_scripts_their_cookies_under_our_prefix() {
        let cookie = parse(
            "csrftoken=t; Path=/admin; Max-Age=30; SameSite=None",
            "/",
            10,
        )
        .unwrap();
        assert_eq!(
            shown(&cookie, 10),
            "__Host-innos_js_csrftoken=t; Path=/; Secure; SameSite=Lax; Max-Age=30"
        );
    }
}
