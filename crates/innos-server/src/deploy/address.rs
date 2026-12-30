use std::collections::BTreeMap;

use super::valid_domain;

const LONGEST_PATH: usize = 200;

pub fn split(address: &str) -> (&str, &str) {
    match address.find('/') {
        Some(at) => address.split_at(at),
        None => (address, ""),
    }
}

pub fn host(address: &str) -> &str {
    split(address).0
}

pub fn valid_host(host: &str) -> bool {
    valid_domain(host.strip_prefix("*.").unwrap_or(host))
}

pub fn read(text: &str) -> Result<String, String> {
    let text = text.trim();
    let (host, path) = split(text);
    let host = host.to_lowercase();
    if !valid_host(&host) {
        return Err(if host.contains('*') {
            format!("{text} isn't a wildcard innaticalOS can use. Put * in place of the whole first part, like *.example.com.")
        } else {
            format!("{text} isn't a domain name, like app.example.com.")
        });
    }
    let path = path.trim_end_matches('/');
    if !valid_path(path) {
        return Err(format!(
            "{text} has a path innaticalOS can't match. Use letters, numbers, dashes, dots, underscores and tildes between slashes, like example.com/api."
        ));
    }
    Ok(format!("{host}{path}"))
}

fn valid_path(path: &str) -> bool {
    path.len() <= LONGEST_PATH
        && path.split('/').skip(1).all(|segment| {
            !matches!(segment, "" | "." | "..")
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
        })
}

pub fn wildcard_for(host: &str) -> Option<String> {
    host.split_once('.').map(|(_, rest)| format!("*.{rest}"))
}

pub fn covers(pattern: &str, host: &str) -> bool {
    pattern == host
        || (pattern.starts_with("*.") && wildcard_for(host).as_deref() == Some(pattern))
}

/// Like `covers`, but a wildcard also stands for several parts, as it does for services with their own encryption.
pub fn covers_below(pattern: &str, host: &str) -> bool {
    let below = |base: &str| host.strip_suffix(base).is_some_and(|rest| rest.len() > 1 && rest.ends_with('.'));
    pattern == host || pattern.strip_prefix("*.").is_some_and(below)
}

/// The path services would see once they decode it, or nothing when they could disagree about it.
pub fn clean(path: &str) -> Option<String> {
    let mut clean = String::with_capacity(path.len());
    for segment in decode(path).split(['/', '\\']) {
        match segment.split(';').next().unwrap_or_default() {
            "" => {}
            "." | ".." => return None,
            name => {
                clean.push('/');
                clean.push_str(name);
            }
        }
    }
    Some(clean)
}

fn decode(path: &str) -> String {
    let bytes = path.as_bytes();
    let digit = |at: usize| char::from(*bytes.get(at)?).to_digit(16);
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%'
            && let (Some(high), Some(low)) = (digit(at + 1), digit(at + 2))
        {
            out.push((high * 16 + low) as u8);
            at += 3;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Among the paths that match, the last one in order is the longest.
pub fn longest<'a, T>(paths: &'a BTreeMap<String, T>, clean: &str) -> Option<&'a T> {
    paths
        .iter()
        .rev()
        .find(|(path, _)| {
            clean
                .strip_prefix(path.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
        .map(|(_, found)| found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_addresses() {
        for (text, address) in [
            ("App.Example.com", "app.example.com"),
            (" example.com/ ", "example.com"),
            ("Example.com/API/v1/", "example.com/API/v1"),
            ("example.com/.well-known", "example.com/.well-known"),
            ("*.Example.com", "*.example.com"),
            ("*.example.com/api", "*.example.com/api"),
        ] {
            assert_eq!(read(text).as_deref(), Ok(address), "{text}");
        }
        for bad in [
            "localhost",
            "https://example.com",
            "example.com//api",
            "example.com/a/../b",
            "example.com/a%2Fb",
            "example.com/a?b=c",
            "example.com/a;b",
            "example.com/a b",
            "*.com",
            "*",
            "*example.com",
            "app.*.example.com",
            "*.*.example.com",
        ] {
            assert!(read(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn wildcards_cover_one_level() {
        assert!(covers("*.example.com", "app.example.com"));
        assert!(covers("*.example.com", "*.example.com"));
        assert!(covers("example.com", "example.com"));
        assert!(!covers("*.example.com", "example.com"));
        assert!(!covers("*.example.com", "a.b.example.com"));
        assert!(!covers("app.example.com", "*.example.com"));
    }

    fn matched(paths: &[&'static str], request: &str) -> Option<&'static str> {
        let paths: BTreeMap<String, &'static str> =
            paths.iter().map(|p| ((*p).to_owned(), *p)).collect();
        longest(&paths, &clean(request)?).copied()
    }

    #[test]
    fn the_longest_path_wins() {
        let paths = ["", "/api", "/api-docs", "/api/v2"];
        for (request, path) in [
            ("/", ""),
            ("/about", ""),
            ("/api", "/api"),
            ("/api/", "/api"),
            ("/api/users", "/api"),
            ("/apis", ""),
            ("/API", ""),
            ("/api-docs/x", "/api-docs"),
            ("/api/v2", "/api/v2"),
            ("/api/v2/users", "/api/v2"),
            ("/api/v20", "/api"),
            ("*", ""),
        ] {
            assert_eq!(matched(&paths, request), Some(path), "{request}");
        }
        assert_eq!(matched(&["/api"], "/"), None);
        assert_eq!(matched(&["/api"], "/other"), None);
    }

    #[test]
    fn odd_paths_reach_the_right_service_or_none() {
        let paths = ["", "/api"];
        for request in [
            "//api/users",
            "/%61pi/users",
            "/api%2Fusers",
            "/api%2fusers",
            "/api\\users",
            "/api;a=b/users",
            "/;a/api",
        ] {
            assert_eq!(matched(&paths, request), Some("/api"), "{request}");
        }
        for request in [
            "/api/../admin",
            "/api/./users",
            "/api/%2e%2e/admin",
            "/api/.%2E/admin",
            "/api%2F..%2Fadmin",
            "/api/..;/admin",
            "/x/..\\api",
        ] {
            assert_eq!(clean(request), None, "{request}");
        }
        assert_eq!(matched(&paths, "/100%"), Some(""));
        assert_eq!(matched(&paths, "/api/a...b"), Some("/api"));
        assert_eq!(matched(&paths, "/api%252Fusers"), Some(""));
    }
}
