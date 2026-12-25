use std::{collections::BTreeMap, net::SocketAddr, time::Duration};

use http_body_util::{BodyExt, Empty, Limited};
use hyper::{Request, body::Bytes, client::conn::http1, header};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;

const WAIT: Duration = Duration::from_secs(3);
const MOST: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gauge {
    pub path: String,
    pub port: u16,
    pub name: String,
    pub target: u32,
    pub shared: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawGauge {
    path: Option<String>,
    port: Option<u16>,
    name: String,
    target: u32,
    #[serde(default)]
    shared: bool,
}

impl RawGauge {
    pub(super) fn check(self, port: Option<u16>, problem: &mut impl FnMut(&str)) -> Option<Gauge> {
        let path = self.path.unwrap_or_else(|| "/metrics".into());
        if !crate::probe::valid_path(&path) {
            problem("Set the path of metric to one like \"/metrics\".");
        }
        if series(&self.name).is_none_or(|(_, rest)| !rest.is_empty()) {
            problem(
                "Set the name of metric to one the service reports, like \"queue_depth\" or \"queue_depth{queue=\\\"mail\\\"}\".",
            );
        }
        if self.target == 0 {
            problem("Set the target of metric to at least 1.");
        }
        let port = self.port.or(port);
        if port.is_none_or(|port| port == 0) {
            problem("Set the port of metric, since the service has no port of its own.");
        }
        Some(Gauge {
            path,
            port: port?,
            name: self.name,
            target: self.target.max(1),
            shared: self.shared,
        })
    }
}

type Series<'a> = (&'a str, BTreeMap<String, String>);

fn series(text: &str) -> Option<(Series<'_>, &str)> {
    let text = text.trim_start();
    let end = text
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != ':')
        .unwrap_or(text.len());
    let (name, rest) = text.split_at(end);
    if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let mut labels = BTreeMap::new();
    let Some(mut rest) = rest.strip_prefix('{') else {
        return Some(((name, labels), rest));
    };
    loop {
        rest = rest.trim_start_matches([' ', ',']);
        if let Some(rest) = rest.strip_prefix('}') {
            return Some(((name, labels), rest));
        }
        let (label, value) = rest.split_once('=')?;
        let mut left = value.trim_start().strip_prefix('"')?.chars();
        let mut value = String::new();
        loop {
            match left.next()? {
                '"' => break,
                '\\' => value.push(match left.next()? {
                    'n' => '\n',
                    other => other,
                }),
                other => value.push(other),
            }
        }
        labels.insert(label.trim().to_owned(), value);
        rest = left.as_str();
    }
}

fn read(text: &str, wanted: &str) -> Option<f64> {
    let ((name, labels), _) = series(wanted)?;
    text.lines()
        .filter_map(|line| {
            let ((found, has), value) = series(line)?;
            let same = found == name && labels.iter().all(|(k, v)| has.get(k) == Some(v));
            same.then(|| value.split_whitespace().next()?.parse::<f64>().ok())?
        })
        .reduce(|sum, value| sum + value)
        .filter(|sum| sum.is_finite() && *sum >= 0.0)
}

pub async fn ask(address: SocketAddr, gauge: &Gauge) -> Option<f64> {
    let asked = async {
        let stream = TcpStream::connect(address).await.ok()?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await.ok()?;
        tokio::spawn(connection);
        let request = Request::get(&gauge.path)
            .header(header::HOST, address.to_string())
            .header(header::USER_AGENT, "innos-metrics")
            .header(header::ACCEPT, "text/plain")
            .body(Empty::<Bytes>::new())
            .ok()?;
        let response = sender.send_request(request).await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        let body = Limited::new(response.into_body(), MOST).collect().await.ok()?;
        read(std::str::from_utf8(&body.to_bytes()).ok()?, &gauge.name)
    };
    tokio::time::timeout(WAIT, asked).await.ok()?
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "# HELP queue_depth Jobs waiting\n\
        # TYPE queue_depth gauge\n\
        queue_depth{queue=\"mail\",zone=\"a, \\\"b\\\" }\"} 12 1700000000\n\
        queue_depth{queue=\"video\"} 30.5\n\
        queue_depth_total 9\n\
        broken NaN\n\
        busy 4e1\n";

    #[test]
    fn reads_and_adds_up_the_named_number() {
        assert_eq!(read(PAGE, "queue_depth"), Some(42.5));
        assert_eq!(read(PAGE, "queue_depth{queue=\"mail\"}"), Some(12.0));
        assert_eq!(read(PAGE, "queue_depth{zone=\"a, \\\"b\\\" }\"}"), Some(12.0));
        assert_eq!(read(PAGE, "busy"), Some(40.0));
    }

    #[test]
    fn what_isnt_there_or_isnt_a_number_is_unknown() {
        for name in ["missing", "broken", "queue_depth{queue=\"none\"}", "HELP"] {
            assert_eq!(read(PAGE, name), None, "{name}");
        }
        assert_eq!(read("<html>queue_depth 4</html>", "queue_depth"), None);
    }

    #[tokio::test]
    async fn asks_a_copy_over_http() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for status in ["200 OK", "500 Oops"] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut asked = [0; 1024];
                let _ = stream.read(&mut asked).await;
                let reply = format!("HTTP/1.1 {status}\r\ncontent-length: 7\r\n\r\nbusy 8\n");
                stream.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let gauge = Gauge {
            path: "/metrics".into(),
            port: address.port(),
            name: "busy".into(),
            target: 1,
            shared: false,
        };
        assert_eq!(ask(address, &gauge).await, Some(8.0));
        assert_eq!(ask(address, &gauge).await, None);
    }
}
