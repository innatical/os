use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use http_body_util::BodyExt;
use tokio::{task::JoinHandle, time::timeout};

use super::Logbook;
use crate::{
    docker::{Container, Docker},
    node::Node,
    services::Services,
};

const PROJECT_LABEL: &str = "com.docker.compose.project";
const FIRST_TAIL: u32 = 2000;
const PARTIAL_MAX: usize = 64 * 1024;
const LOOK_EVERY: Duration = Duration::from_secs(5);
const PRUNE_EVERY: Duration = Duration::from_secs(10 * 60);
const FLUSH_WITHIN: Duration = Duration::from_secs(30);

#[derive(Default)]
struct Demux {
    tty: bool,
    frames: Vec<u8>,
    partial: [Vec<u8>; 2],
}

impl Demux {
    fn new(tty: bool) -> Self {
        Self { tty, ..Self::default() }
    }

    fn feed(&mut self, data: &[u8], lines: &mut Vec<String>) {
        if self.tty {
            Self::split(&mut self.partial[0], data, lines);
            return;
        }
        self.frames.extend_from_slice(data);
        let mut used = 0;
        while self.frames.len() - used >= 8 {
            let header = &self.frames[used..used + 8];
            let size = u32::from_be_bytes([header[4], header[5], header[6], header[7]]) as usize;
            if self.frames.len() - used - 8 < size {
                break;
            }
            let which = usize::from(header[0] == 2);
            let payload = self.frames[used + 8..used + 8 + size].to_vec();
            Self::split(&mut self.partial[which], &payload, lines);
            used += 8 + size;
        }
        self.frames.drain(..used);
    }

    fn split(partial: &mut Vec<u8>, data: &[u8], lines: &mut Vec<String>) {
        partial.extend_from_slice(data);
        while let Some(end) = partial.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = partial.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line[..end]);
            lines.push(line.trim_end_matches('\r').to_owned());
        }
        if partial.len() > PARTIAL_MAX {
            lines.push(String::from_utf8_lossy(partial).into_owned());
            partial.clear();
        }
    }

    fn finish(&mut self, lines: &mut Vec<String>) {
        for partial in &mut self.partial {
            if !partial.is_empty() {
                lines.push(String::from_utf8_lossy(partial).into_owned());
                partial.clear();
            }
        }
    }
}

fn docker_since(at: &str) -> Option<String> {
    let at: jiff::Timestamp = at.parse().ok()?;
    Some(format!("{}.{:09}", at.as_second(), at.subsec_nanosecond()))
}

async fn collected(services: &Services, container: &Container) -> Option<(String, String)> {
    let service = container
        .labels
        .get(PROJECT_LABEL)?
        .strip_prefix(crate::services::PREFIX)?;
    let name = container.names.first()?.trim_start_matches('/');
    let fine = crate::services::valid_name(service)
        && !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b));
    (fine && services.exists(service).await).then(|| (service.to_owned(), name.to_owned()))
}

async fn read(book: &Logbook, docker: &Docker, id: &str, service: &str, container: &str, follow: bool) {
    let tty = docker
        .inspect(id)
        .await
        .ok()
        .and_then(|found| found["Config"]["Tty"].as_bool())
        .unwrap_or(false);
    let from = match book.cursor(id).await.and_then(|at| docker_since(&at)) {
        Some(since) => format!("since={since}"),
        None => format!("tail={FIRST_TAIL}"),
    };
    let query = format!(
        "stdout=1&stderr=1&timestamps=1&{from}{}",
        if follow { "&follow=1" } else { "" }
    );
    let Ok(mut body) = docker.log_stream(id, &query).await else {
        return;
    };
    let mut demux = Demux::new(tty);
    let mut lines = Vec::new();
    while let Some(Ok(frame)) = body.frame().await {
        if let Ok(data) = frame.into_data() {
            demux.feed(&data, &mut lines);
        }
        if !lines.is_empty() {
            book.take(id, service, container, std::mem::take(&mut lines)).await;
        }
    }
    demux.finish(&mut lines);
    book.take(id, service, container, lines).await;
}

pub async fn flush(services: &Services, name: &str) {
    let project = format!("{}{name}", crate::services::PREFIX);
    let Ok(containers) = services.docker_api().listed().await else {
        return;
    };
    let reads = containers
        .iter()
        .filter(|c| c.labels.get(PROJECT_LABEL) == Some(&project))
        .map(|c| async move {
            if let Some((service, container)) = collected(services, c).await {
                read(&services.logbook, services.docker_api(), &c.id, &service, &container, false).await;
            }
        });
    let _ = timeout(FLUSH_WITHIN, futures_util::future::join_all(reads)).await;
}

pub async fn keep_collecting(node: Node) {
    let book = node.services.logbook.clone();
    book.load().await;
    let mut following: HashMap<String, JoinHandle<()>> = HashMap::new();
    let mut pruned: Option<Instant> = None;
    loop {
        let me = node.cluster.me().await;
        book.set_source(me.map_or_else(|| super::LOCAL.to_owned(), |me| me.to_string()));
        let reading = node.cluster.deploy_reading().await;
        if me.is_some() && reading.is_current() {
            let logs = reading.spec().and_then(|spec| spec.logs.as_ref());
            book.set_keep(logs.map(|logs| logs.keep).unwrap_or_default()).await;
        }
        if let Ok(containers) = node.docker.listed().await {
            following.retain(|_, task| !task.is_finished());
            let live: HashSet<String> = containers.iter().map(|c| c.id.clone()).collect();
            for container in containers.iter().filter(|c| c.state == "running") {
                if following.contains_key(&container.id) {
                    continue;
                }
                let Some((service, name)) = collected(&node.services, container).await else {
                    continue;
                };
                let (book, docker, id) = (book.clone(), node.docker.clone(), container.id.clone());
                following.insert(
                    container.id.clone(),
                    tokio::spawn(async move {
                        read(&book, &docker, &id, &service, &name, true).await;
                    }),
                );
            }
            book.save_cursors(&live).await;
        }
        if pruned.is_none_or(|at| at.elapsed() >= PRUNE_EVERY) {
            book.prune().await;
            pruned = Some(Instant::now());
        }
        tokio::time::sleep(LOOK_EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(stream: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![stream, 0, 0, 0];
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn splits_docker_frames_into_lines() {
        let mut demux = Demux::new(false);
        let mut lines = Vec::new();
        let bytes = [frame(1, b"a 1\nb "), frame(2, b"err\r\n"), frame(1, b"2\n")].concat();
        let (first, rest) = bytes.split_at(11);
        demux.feed(first, &mut lines);
        demux.feed(rest, &mut lines);
        assert_eq!(lines, ["a 1", "err", "b 2"]);
        let mut tty = Demux::new(true);
        let mut lines = Vec::new();
        tty.feed(b"x\ny", &mut lines);
        tty.finish(&mut lines);
        assert_eq!(lines, ["x", "y"]);
    }

    #[test]
    fn docker_takes_since_in_unix_seconds() {
        assert_eq!(
            docker_since("2026-12-21T10:00:00.000000123Z").unwrap(),
            "1797847200.000000123"
        );
    }
}
