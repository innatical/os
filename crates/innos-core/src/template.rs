use std::collections::BTreeMap;

use axum::http::StatusCode;

use crate::{
    error::{AppError, Result},
    visits,
};

pub struct Values {
    pub version: String,
    pub port: u16,
    pub timezone: String,
    pub secrets: BTreeMap<String, String>,
    pub settings: BTreeMap<String, String>,
    pub domain: Option<String>,
}

fn safe_timezone(timezone: &str) -> &str {
    let valid = (1..=64).contains(&timezone.len())
        && timezone
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/_+-".contains(&b));
    if valid { timezone } else { "UTC" }
}

pub fn valid_setting(name: &str, value: &str) -> bool {
    secret_name(name) && value.chars().count() <= 1000 && !value.chars().any(char::is_control)
}

fn quoted(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('$', "$$")
}

fn secret_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn valid_digest(digest: &str) -> bool {
    digest.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

pub fn pinned(version: &str, digest: &str) -> String {
    format!("{version}@{digest}")
}

pub fn tag(version: &str) -> &str {
    version.split_once('@').map_or(version, |(tag, _)| tag)
}

fn valid_reference(version: &str) -> bool {
    match version.split_once('@') {
        Some((tag, digest)) => valid_version(tag) && valid_digest(digest),
        None => valid_version(version),
    }
}

pub fn valid_version(version: &str) -> bool {
    (1..=40).contains(&version.len())
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".+-_".contains(&b))
}

pub fn fill(template: &str, values: &mut Values) -> Result<String> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        let Some(end) = rest[start..].find("}}") else {
            break;
        };
        let inner = rest[start + 2..start + end].trim();
        let value = match inner.split_once(':') {
            None if inner == "port" => Some(values.port.to_string()),
            None if inner == "version" && valid_reference(&values.version) => {
                Some(values.version.clone())
            }
            None if inner == "timezone" => Some(safe_timezone(&values.timezone).to_owned()),
            None if inner == "domain" => match &values.domain {
                Some(domain) if crate::deploy::valid_domain(domain) => Some(domain.clone()),
                _ => return Err(AppError::Api(StatusCode::BAD_REQUEST, "missing_domain")),
            },
            Some(("secret", name)) if secret_name(name) => {
                if !values.secrets.contains_key(name) {
                    values.secrets.insert(name.to_owned(), visits::random()?);
                }
                values.secrets.get(name).cloned()
            }
            Some(("setting", name)) => match values.settings.get(name) {
                Some(value) if valid_setting(name, value) => Some(quoted(value)),
                _ => return Err(AppError::Api(StatusCode::BAD_REQUEST, "missing_setting")),
            },
            _ => None,
        };
        out.push_str(&rest[..start]);
        match value {
            Some(value) => out.push_str(&value),
            None => out.push_str(&rest[start..start + end + 2]),
        }
        rest = &rest[start + end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values() -> Values {
        Values {
            version: "2.5.12".into(),
            port: 8085,
            timezone: "Europe/London".into(),
            secrets: BTreeMap::new(),
            settings: BTreeMap::new(),
            domain: None,
        }
    }

    #[test]
    fn fills_port_time_zone_and_one_secret_per_name() {
        let mut values = values();
        let out = fill(
            "v: {{version}}\np: {{port}}\ntz: {{ timezone }}\na: {{secret:DB}}\nb: {{secret:DB}}\nc: {{secret:ADMIN}}\nkeep: {{other}} {{",
            &mut values,
        )
        .unwrap();
        let db = &values.secrets["DB"];
        assert_eq!(db.len(), 43);
        assert_ne!(db, &values.secrets["ADMIN"]);
        assert!(out.starts_with("v: 2.5.12\np: 8085\ntz: Europe/London\n"));
        assert!(out.contains(&format!("a: {db}\nb: {db}\n")));
        assert!(out.ends_with("keep: {{other}} {{"));
    }

    #[test]
    fn keeps_secrets_across_updates() {
        let mut values = values();
        let first = fill("{{secret:DB}}", &mut values).unwrap();
        let second = fill("{{secret:DB}} {{secret:NEW}}", &mut values).unwrap();
        assert!(second.starts_with(&first));
        assert_eq!(values.secrets.len(), 2);
    }

    #[test]
    fn time_zones_cannot_break_out_of_the_file() {
        let mut values = values();
        values.timezone = "UTC\"\n  privileged: true".into();
        assert_eq!(fill("{{timezone}}", &mut values).unwrap(), "UTC");
    }

    #[test]
    fn settings_stay_inside_their_quotes() {
        let mut values = values();
        values
            .settings
            .insert("NAME".into(), r#"a"b\c $HOME"#.into());
        assert_eq!(
            fill(r#"n: "{{setting:NAME}}""#, &mut values).unwrap(),
            r#"n: "a\"b\\c $$HOME""#
        );
        values
            .settings
            .insert("BAD".into(), "x\n  privileged: true".into());
        assert!(fill(r#""{{setting:BAD}}""#, &mut values).is_err());
        assert!(fill(r#""{{setting:MISSING}}""#, &mut values).is_err());
    }

    #[test]
    fn domains_are_filled_only_when_given_and_valid() {
        let mut values = values();
        assert!(fill("url: https://{{domain}}", &mut values).is_err());
        values.domain = Some("blog.example.com".into());
        assert_eq!(
            fill("url: https://{{domain}}", &mut values).unwrap(),
            "url: https://blog.example.com"
        );
        values.domain = Some("x.com\n  privileged: true".into());
        assert!(fill("{{domain}}", &mut values).is_err());
    }

    #[test]
    fn versions_are_plain() {
        let digest = format!("sha256:{}", "0".repeat(64));
        let mut values = values();
        values.version = pinned("2.5.12", &digest);
        let out = fill("image: a:{{version}}", &mut values).unwrap();
        assert_eq!(out, format!("image: a:2.5.12@{digest}"));
        assert_eq!(tag(&values.version), "2.5.12");
        values.version = "2.5.12@sha256:x".into();
        assert_eq!(fill("{{version}}", &mut values).unwrap(), "{{version}}");
        assert!(!valid_digest(&digest.to_uppercase()) && !valid_digest("sha256:"));
        assert!(valid_version("2.5.12"));
        assert!(valid_version("26.11.2-beta.1"));
        for bad in ["", "a b", "1/2", "x\"y", &"1".repeat(41)] {
            assert!(!valid_version(bad), "{bad}");
        }
    }
}
