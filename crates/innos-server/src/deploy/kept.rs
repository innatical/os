use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

use super::env_name;

#[derive(Clone, Deserialize)]
#[serde(untagged)]
pub(super) enum RawSecret {
    Name(String),
    File(RawFile),
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawFile {
    name: String,
    file: String,
}

/// Every secret's name, and where the ones that are files go in the container.
pub(super) fn split(raw: Vec<RawSecret>, problem: &mut impl FnMut(&str)) -> (Vec<String>, BTreeMap<String, String>) {
    let mut names = BTreeSet::new();
    let mut kept = BTreeMap::new();
    let mut files = Vec::new();
    for secret in raw {
        match secret {
            RawSecret::Name(name) => {
                names.insert(name);
            }
            RawSecret::File(file) => files.push(file),
        }
    }
    for RawFile { name, file } in files {
        if !names.insert(name.clone()) {
            problem(&format!("{name} is listed twice in secrets. Use it as a file or a variable, not both."));
        }
        kept.insert(env_name(&name).to_owned(), file);
    }
    (names.into_iter().collect(), kept)
}

/// The signal a service gets when one of its files changes.
pub(super) fn reload(raw: Option<String>, files: bool, problem: &mut impl FnMut(&str)) -> Option<String> {
    let raw = raw?;
    let signal = match raw.starts_with("SIG") {
        true => raw,
        false => format!("SIG{raw}"),
    };
    if !["SIGHUP", "SIGUSR1", "SIGUSR2", "SIGWINCH"].contains(&signal.as_str()) {
        problem("Set reload to the signal that makes the service read its files again, \"HUP\", \"USR1\", \"USR2\" or \"WINCH\".");
    }
    if !files {
        problem("reload is for secrets that are files, like { name = \"TLS_KEY\", file = \"/run/secrets/tls.key\" }.");
    }
    Some(signal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deploy::{Spec, parse_toml, reading::needs, run::{Secrets, revisions_at}};
    use crate::vaults::Place;

    fn read(extra: &str) -> Result<Spec, String> {
        let file = format!("[services.web]\nimage = 'acme/web'\nbackground = true\n{extra}\n");
        parse_toml(&file).map_err(|problems| problems.iter().map(|p| p.message.clone()).collect::<Vec<_>>().join("\n"))
    }

    #[test]
    fn a_secret_can_be_a_file() {
        let spec = read("secrets = ['API_KEY', { name = 'shared/TLS_KEY', file = '/run/secrets/tls.key' }]\nreload = 'HUP'").unwrap();
        let web = &spec.services["web"];
        assert_eq!(web.secrets, ["API_KEY", "shared/TLS_KEY"]);
        assert_eq!(web.container().unwrap().kept, BTreeMap::from([("TLS_KEY".into(), "/run/secrets/tls.key".into())]));
        assert_eq!(web.reload.as_deref(), Some("SIGHUP"));
        assert!(needs(&spec).contains("secret-files"));
        for (wrong, says) in [
            ("secrets = [{ name = 'KEY', file = 'tls.key' }]", "KEY"),
            ("secrets = ['KEY', { name = 'KEY', file = '/run/key' }]", "listed twice"),
            ("secrets = [{ name = 'KEY', file = '/run/key' }]\nenv = { X = '${KEY}' }", "is a file"),
            ("secrets = [{ name = 'KEY', file = '/data' }]\ntmpfs = ['/data']", "one volume"),
            ("secrets = [{ name = 'KEY', file = '/run/key' }]\nreload = 'KILL'", "Set reload"),
            ("secrets = ['KEY']\nreload = 'HUP'", "secrets that are files"),
        ] {
            assert!(read(wrong).unwrap_err().contains(says), "{wrong}: {:?}", read(wrong));
        }
    }

    #[test]
    fn a_changed_file_only_replaces_copies_that_cant_reload() {
        let revision = |extra: &str, key: &str| {
            let spec = read(&format!("secrets = [{{ name = 'KEY', file = '/run/key' }}]\n{extra}")).unwrap();
            let values = BTreeMap::from([("KEY".to_owned(), (key.to_owned(), Place::Service))]);
            let secrets = Secrets { values: BTreeMap::from([("web".to_owned(), values)]), ..Secrets::default() };
            revisions_at(&spec, None, &secrets)["web"].clone()
        };
        assert_ne!(revision("", "one"), revision("", "two"));
        assert_eq!(revision("reload = 'HUP'", "one"), revision("reload = 'HUP'", "two"));
    }

    #[tokio::test]
    async fn the_deploy_only_says_where_the_file_is() {
        let spec = read("secrets = ['API_KEY', { name = 'TLS_KEY', file = '/run/secrets/tls.key' }]").unwrap();
        let secrets = BTreeMap::from([("API_KEY".to_owned(), "plain".to_owned()), ("TLS_KEY".to_owned(), "hidden".to_owned())]);
        let compose = spec.services["web"].container().unwrap().compose("web", None, &secrets, &BTreeMap::new()).await.unwrap();
        assert!(!compose.contains("hidden") && compose.contains("plain"), "{compose}");
        let compose: serde_json::Value = serde_json::from_str(&compose).unwrap();
        let mount = &compose["services"]["web"]["volumes"][0];
        assert_eq!(mount["source"], "/run/innos-secrets/web/TLS_KEY");
        assert_eq!((&mount["target"], &mount["read_only"]), (&"/run/secrets/tls.key".into(), &true.into()));
    }
}
