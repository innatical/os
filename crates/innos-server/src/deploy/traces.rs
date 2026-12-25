use std::collections::BTreeMap;

use hyper::header::{HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};

use super::{Container, Problem, ServiceSpec, Spec, container::references, outlet::To};

/// Where OpenTelemetry collectors take HTTP.
const PORT: u16 = 4318;

/// Where the parts of a request go, so that people can see what happened to it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Traces {
    pub to: To,
    #[serde(default)]
    pub port: u16,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// How many of the requests to keep, from 0 to 1.
    pub share: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawTraces {
    service: Option<String>,
    url: Option<String>,
    port: Option<u16>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    share: Option<f64>,
}

pub(super) fn check(raw: RawTraces, services: &BTreeMap<String, ServiceSpec>) -> Result<Traces, Vec<Problem>> {
    let mut problems = Vec::new();
    let mut problem = |text: String| problems.push(Problem::file(text));
    let url = raw.url.map(|url| url.trim_end_matches('/').trim_end_matches("/v1/traces").to_owned());
    let to = To::read("traces", raw.service, url, services, &mut problem);
    let mut port = 0;
    match &to {
        Some(To::Url(url)) => {
            if crate::alerts::valid_webhook(url).is_err() {
                problem("Set url in [traces] to the address of an OpenTelemetry endpoint, like \"https://otel.example.com\".".into());
            }
            if raw.port.is_some() {
                problem("Put the port in the url in [traces], because port only goes with a service.".into());
            }
        }
        Some(To::Service(service)) => {
            let open = services.get(service).and_then(ServiceSpec::container);
            let listens = |port: u16| open.is_some_and(|c| c.port == Some(port) || c.ports.contains(&port));
            port = raw.port.unwrap_or(PORT);
            if open.is_some() && !listens(port) {
                problem(format!("{service} doesn't list port {port}, which traces go to. Add it to its ports, or set port in [traces]."));
            }
        }
        None => {}
    }
    for (name, value) in &raw.headers {
        if HeaderName::try_from(name.as_str()).is_err() || HeaderValue::from_str(value).is_err() {
            problem(format!("The header {name} in [traces] isn't valid."));
        }
        for secret in references(value).into_iter().filter(|secret| !super::valid_secret(secret)) {
            problem(format!("{secret} isn't a valid secret name. Use capital letters, numbers and _."));
        }
    }
    let share = raw.share.unwrap_or(1.0);
    if !(0.0..=1.0).contains(&share) {
        problem("Set share in [traces] to a number from 0 to 1, like 0.1 for one in ten requests.".into());
    }
    match to {
        Some(to) if problems.is_empty() => Ok(Traces { to, port, headers: raw.headers, share }),
        _ => Err(problems),
    }
}

impl Traces {
    fn address(&self) -> String {
        match &self.to {
            To::Url(url) => url.clone(),
            To::Service(service) => format!("http://{}:{}", crate::databases::address(service), self.port),
        }
    }
}

impl Spec {
    /// Tells the services that want it where their own traces go.
    pub(super) fn point_at_traces(&mut self) -> Vec<Problem> {
        let wants: Vec<(String, Option<String>, String)> = {
            let services = self.services.iter().filter_map(|(name, s)| Some((name, s.container()?)));
            let jobs = self.jobs.iter().map(|(name, job)| (name, &job.container));
            let all = services.chain(jobs).filter(|(_, container)| container.traces);
            all.map(|(name, _)| (name.clone(), self.project_of(name).map(str::to_owned), self.short(name).to_owned())).collect()
        };
        let Some(address) = self.traces.as_ref().map(Traces::address) else {
            let text = "traces needs somewhere to send them. Add [traces] to the cluster file with a service or url.";
            return wants.iter().map(|(name, _, _)| Problem::service(name, text)).collect();
        };
        for (name, project, short) in wants {
            let Some(container) = self.container_mut(&name) else { continue };
            let space = project.map(|project| ("OTEL_RESOURCE_ATTRIBUTES", format!("service.namespace={project}")));
            let given = [
                ("OTEL_EXPORTER_OTLP_ENDPOINT", address.clone()),
                ("OTEL_EXPORTER_OTLP_PROTOCOL", "http/protobuf".to_owned()),
                ("OTEL_SERVICE_NAME", short),
            ];
            for (key, value) in given.into_iter().chain(space) {
                container.env.entry(key.to_owned()).or_insert(value);
            }
        }
        Vec::new()
    }

    fn container_mut(&mut self, name: &str) -> Option<&mut Container> {
        match self.services.get_mut(name) {
            Some(service) => match &mut service.source {
                super::Source::Container(container) => Some(container),
                _ => None,
            },
            None => self.jobs.get_mut(name).map(|job| &mut job.container),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deploy::{merge_as, parse_toml, reading::needs};

    const COLLECTOR: &str = "[services.collector]\nimage = 'acme/collector'\nport = 8888\nports = [4318]\n";

    #[test]
    fn services_learn_where_traces_go() {
        let root = format!("[traces]\nservice = 'collector'\nshare = 0.25\n{COLLECTOR}");
        let shop = "[services.web]\nimage = 'acme/web'\nport = 80\ntraces = true\nenv = { OTEL_SERVICE_NAME = 'storefront' }\n\
            [services.quiet]\nimage = 'acme/web'\nport = 80\n[jobs.tidy]\nfrom = 'web'\ncommand = ['tidy']\nschedule = '0 3 * * *'\n";
        let projects = BTreeMap::from([("shop".to_owned(), shop.to_owned())]);
        let spec = parse_toml(&merge_as(&root, &projects, &BTreeMap::from([("shop".to_owned(), true)])).unwrap()).unwrap();
        assert!(needs(&spec).contains("traces"));
        let traces = spec.traces.as_ref().unwrap();
        assert_eq!((&traces.to, traces.port, traces.share), (&To::Service("collector".into()), 4318, 0.25));
        let env = &spec.services["shop-web"].container().unwrap().env;
        assert_eq!(env["OTEL_EXPORTER_OTLP_ENDPOINT"], "http://collector.innos:4318");
        assert_eq!((env["OTEL_SERVICE_NAME"].as_str(), env["OTEL_RESOURCE_ATTRIBUTES"].as_str()), ("storefront", "service.namespace=shop"));
        assert!(spec.jobs["shop-tidy"].container.env.contains_key("OTEL_EXPORTER_OTLP_ENDPOINT"));
        assert!(spec.services["shop-quiet"].container().unwrap().env.is_empty());
    }

    #[test]
    fn traces_can_go_to_a_service_outside() {
        let spec = parse_toml("[traces]\nurl = 'https://otel.example.com/v1/traces'\nheaders = { x-key = '${TRACE_KEY}' }\n").unwrap();
        assert_eq!(spec.traces.unwrap().to, To::Url("https://otel.example.com".into()));
        for wrong in [
            "[traces]\n",
            "[traces]\nurl = 'otel'\n",
            "[traces]\nurl = 'https://otel.example.com'\nshare = 2.0\n",
            "[traces]\nservice = 'gone'\n",
            "[traces]\nservice = 'collector'\n[services.collector]\nimage = 'a'\nport = 80\n",
            "[services.web]\nimage = 'a'\nport = 80\ntraces = true\n",
        ] {
            assert!(parse_toml(wrong).is_err(), "{wrong}");
        }
    }
}
