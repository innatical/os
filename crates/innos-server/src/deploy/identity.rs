use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::{Container, Problem, Spec, address};

/// Where a container finds its tokens.
pub const DIR: &str = "/run/innos/identity";

/// The clouds a service signs in to by proving who it is.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aws: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub google: Option<Google>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub azure: Option<Azure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Google {
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Azure {
    pub tenant: String,
    pub client: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawIssuer {
    domain: String,
}

impl RawIssuer {
    pub fn check(self) -> Result<String, &'static str> {
        let domain = self.domain.trim().to_lowercase();
        match address::valid_host(&domain) && !domain.contains('*') {
            true => Ok(domain),
            false => Err("Set domain under [identity] to a domain that points at your entries, like \"id.example.com\"."),
        }
    }
}

fn plain(text: &str, most: usize) -> bool {
    (1..=most).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_graphic())
}

impl Identity {
    pub fn problems(&self) -> Vec<&'static str> {
        let mut problems = Vec::new();
        let role = |arn: &str| {
            let parts: Vec<&str> = arn.splitn(6, ':').collect();
            matches!(parts[..], ["arn", part, "iam", "", account, role]
                if part.starts_with("aws") && account.len() == 12 && account.bytes().all(|b| b.is_ascii_digit()) && role.starts_with("role/"))
                && plain(arn, 2048)
        };
        if self.aws.as_ref().is_some_and(|arn| !role(arn)) {
            problems.push("Set aws in identity to a role, like \"arn:aws:iam::123456789012:role/web\".");
        }
        let provider = |name: &str| {
            let parts: Vec<&str> = name.split('/').collect();
            matches!(parts[..], ["projects", _, "locations", _, "workloadIdentityPools", _, "providers", _]) && plain(name, 512)
        };
        if let Some(google) = &self.google {
            if !provider(&google.provider) {
                problems.push(
                    "Set provider in identity to a workload identity provider, like \"projects/123456/locations/global/workloadIdentityPools/innos/providers/innos\".",
                );
            }
            if google.account.as_ref().is_some_and(|account| !plain(account, 256) || !account.contains('@')) {
                problems.push("Set account in identity to a service account, like \"web@acme.iam.gserviceaccount.com\".");
            }
        }
        let id = |text: &str| text.len() == 36 && text.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
        if self.azure.as_ref().is_some_and(|azure| !id(&azure.tenant) || !id(&azure.client)) {
            problems.push("Set tenant and client in identity to the IDs that Azure shows for the app registration or managed identity.");
        }
        if self.audience.as_ref().is_some_and(|audience| !plain(audience, 256)) {
            problems.push("Set audience in identity to who the token is for, like \"https://vault.example.com\".");
        }
        if *self == Self::default() {
            problems.push("Say who identity is for, with aws, google, azure or audience.");
        }
        problems
    }

    /// The tokens a service gets, by the name of their files, and who each one is for.
    pub fn tokens(&self) -> Vec<(&'static str, String)> {
        let google = self.google.as_ref().map(|google| ("google", format!("https://iam.googleapis.com/{}", google.provider)));
        [
            self.aws.as_ref().map(|_| ("aws", "sts.amazonaws.com".to_owned())),
            google,
            self.azure.as_ref().map(|_| ("azure", "api://AzureADTokenExchange".to_owned())),
            self.audience.clone().map(|audience| ("token", audience)),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// What Google's libraries need to swap the token for access.
    pub fn google_file(&self) -> Option<String> {
        let google = self.google.as_ref()?;
        let mut file = json!({
            "type": "external_account",
            "audience": format!("//iam.googleapis.com/{}", google.provider),
            "subject_token_type": "urn:ietf:params:oauth:token-type:jwt",
            "token_url": "https://sts.googleapis.com/v1/token",
            "credential_source": { "file": format!("{DIR}/google") },
        });
        if let Some(account) = &google.account {
            let url = format!("https://iamcredentials.googleapis.com/v1/projects/-/serviceAccounts/{account}:generateAccessToken");
            file["service_account_impersonation_url"] = json!(url);
        }
        Some(file.to_string())
    }

    fn env(&self, service: &str) -> Vec<(&'static str, String)> {
        let mut env = Vec::new();
        if let Some(role) = &self.aws {
            env.push(("AWS_ROLE_ARN", role.clone()));
            env.push(("AWS_ROLE_SESSION_NAME", service.to_owned()));
            env.push(("AWS_WEB_IDENTITY_TOKEN_FILE", format!("{DIR}/aws")));
        }
        if self.google.is_some() {
            env.push(("GOOGLE_APPLICATION_CREDENTIALS", format!("{DIR}/google.json")));
        }
        if let Some(azure) = &self.azure {
            env.push(("AZURE_TENANT_ID", azure.tenant.clone()));
            env.push(("AZURE_CLIENT_ID", azure.client.clone()));
            env.push(("AZURE_AUTHORITY_HOST", "https://login.microsoftonline.com/".into()));
            env.push(("AZURE_FEDERATED_TOKEN_FILE", format!("{DIR}/azure")));
        }
        if self.audience.is_some() {
            env.push(("INNOS_IDENTITY_TOKEN_FILE", format!("{DIR}/token")));
        }
        env
    }

    pub(super) fn mount(&self, service: &str, entry: &mut Map<String, Value>) {
        if let Some(environment) = entry.entry("environment").or_insert_with(|| json!({})).as_object_mut() {
            for (name, value) in self.env(service) {
                environment.entry(name).or_insert(json!(value));
            }
        }
        if let Some(mounts) = entry.entry("volumes").or_insert_with(|| json!([])).as_array_mut() {
            mounts.push(json!({
                "type": "bind",
                "source": crate::identity::folder(service),
                "target": DIR,
                "read_only": true,
                "bind": { "create_host_path": false },
            }));
        }
    }
}

impl Spec {
    /// Every service and job that proves who it is.
    pub fn identified(&self) -> impl Iterator<Item = (&String, &Container)> {
        let services = self.services.iter().filter_map(|(name, s)| Some((name, s.container()?)));
        let jobs = self.jobs.iter().map(|(name, job)| (name, &job.container));
        services.chain(jobs).filter(|(_, container)| container.identity.is_some())
    }

    /// A service that's being tried out next to its old version goes by the same name.
    pub fn known_as<'a>(&'a self, name: &'a str) -> &'a str {
        self.rollouts.from.get(name).map_or(name, String::as_str)
    }

    /// What tokens call a service: its project, and its name there.
    pub fn subject(&self, name: &str) -> String {
        let name = self.known_as(name);
        match self.project_of(name) {
            Some(project) => format!("project:{project}:{}", self.short(name)),
            None => format!("cluster:{name}"),
        }
    }

    pub(super) fn identity_problems(&self) -> Vec<Problem> {
        let Some(domain) = &self.identity else {
            let text = "identity needs an address where others can check who this is. Add [identity] with a domain to the cluster file, like domain = \"id.example.com\".";
            return self.identified().map(|(name, _)| Problem::service(name, text)).collect();
        };
        let used = self.services.iter().filter(|(_, service)| service.domains.iter().any(|d| address::host(d) == domain));
        used.map(|(name, _)| Problem::service(name, format!("{domain} is the domain of [identity], so no service can use it."))).collect()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::deploy::{merge_as, parse_toml, reading::needs};

    fn read(root: &str, identity: &str) -> Result<Spec, Vec<Problem>> {
        let shop = format!("[services.web]\nimage = 'acme/web'\nbackground = true\nidentity = {identity}\n[jobs.tidy]\nfrom = 'web'\ncommand = ['tidy']\nschedule = '0 3 * * *'\n");
        let projects = BTreeMap::from([("shop".to_owned(), shop)]);
        parse_toml(&merge_as(root, &projects, &BTreeMap::from([("shop".to_owned(), true)])).unwrap())
    }

    const ROOT: &str = "[identity]\ndomain = 'id.example.com'\n";

    #[tokio::test]
    async fn a_service_says_who_it_is_to_a_cloud() {
        let spec = read(ROOT, "{ aws = 'arn:aws:iam::123456789012:role/web' }").unwrap();
        assert!(needs(&spec).contains("identity"));
        assert_eq!(spec.subject("shop-web"), "project:shop:web");
        assert_eq!(spec.identified().map(|(name, _)| spec.subject(name)).collect::<Vec<_>>(), ["project:shop:web", "project:shop:tidy"]);
        assert_eq!(spec.subject("gateway"), "cluster:gateway");
        let compose = spec.services["shop-web"].container().unwrap().compose("shop-web", None, &BTreeMap::new(), &BTreeMap::new()).await.unwrap();
        let compose: Value = serde_json::from_str(&compose).unwrap();
        let web = &compose["services"]["shop-web"];
        assert_eq!(web["environment"]["AWS_WEB_IDENTITY_TOKEN_FILE"], "/run/innos/identity/aws");
        assert_eq!(web["volumes"][0]["source"], "/run/innos-secrets/shop-web/identity");
    }

    #[test]
    fn each_cloud_gets_a_token_of_its_own() {
        let google = "google = { provider = 'projects/1/locations/global/workloadIdentityPools/a/providers/b', account = 'web@acme.iam.gserviceaccount.com' }";
        let azure = "azure = { tenant = '11111111-2222-3333-4444-555555555555', client = '11111111-2222-3333-4444-555555555556' }";
        let spec = read(ROOT, &format!("{{ {google}, {azure}, audience = 'https://vault.example.com' }}")).unwrap();
        let identity = spec.services["shop-web"].container().unwrap().identity.clone().unwrap();
        let tokens = identity.tokens();
        assert_eq!(tokens.iter().map(|(file, _)| *file).collect::<Vec<_>>(), ["google", "azure", "token"]);
        assert!(tokens[0].1.starts_with("https://iam.googleapis.com/projects/1/"));
        assert!(identity.google_file().unwrap().contains("web@acme.iam.gserviceaccount.com:generateAccessToken"));
        assert_eq!(identity.env("web").len(), 6);
    }

    #[test]
    fn says_what_is_missing() {
        let aws = "{ aws = 'arn:aws:iam::123456789012:role/web' }";
        assert!(read("", aws).unwrap_err()[0].message.contains("Add [identity]"));
        assert!(read("[identity]\ndomain = '*.example.com'\n", aws).is_err());
        let taken = format!("{ROOT}[services.site]\nimage = 'a'\nport = 80\ndomains = ['id.example.com']\n");
        assert!(read(&taken, aws).unwrap_err()[0].message.contains("no service can use it"));
        for wrong in ["{}", "{ aws = 'web' }", "{ aws = 'arn:aws:iam::1:role/web' }", "{ google = { provider = 'innos' } }", "{ azure = { tenant = 'a', client = 'b' } }", "{ audience = '' }", "{ cloud = 'x' }"] {
            assert!(read(ROOT, wrong).is_err(), "{wrong}");
        }
    }
}
