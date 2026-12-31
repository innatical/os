use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use innos::error::{AppError, Result};
use tokio::{
    io::AsyncWriteExt,
    time::{Instant, timeout},
};

use super::Services;
use crate::{
    databases::{Database, Stats},
    exec::{self, Attached},
};

const ANSWERS_WITHIN: Duration = Duration::from_secs(10);
const SIZES_FOR: Duration = Duration::from_secs(60);
const LONGEST: usize = 4 << 20;

type Held = Arc<tokio::sync::Mutex<Option<Asker>>>;

/// Sessions with the databases on this server. Starting a program in a container costs far more than asking.
#[derive(Default)]
pub(super) struct Askers {
    open: Mutex<HashMap<String, Held>>,
    sizes: Mutex<HashMap<String, Sizes>>,
}

struct Asker {
    container: String,
    attached: Attached,
    turn: u64,
}

struct Sizes {
    container: String,
    at: Instant,
    total: u64,
    inside: BTreeMap<String, u64>,
}

impl Sizes {
    /// False when there's a database that hasn't been measured.
    fn fill(&self, stats: &mut Stats) -> bool {
        stats.size = self.total;
        stats.inside.iter_mut().all(|inside| {
            let known = self.inside.get(&inside.name);
            inside.size = known.copied().unwrap_or(0);
            known.is_some()
        })
    }
}

fn no_answer() -> AppError {
    crate::failed::compose("the database didn't answer".into())
}

impl Asker {
    async fn open(socket: &Path, container: &str, database: &Database) -> Result<Self> {
        let id = exec::make(socket, container, &database.session(), &[], false).await?;
        let attached = exec::attach(socket, &id, false).await?;
        Ok(Self {
            container: container.to_owned(),
            attached,
            turn: 0,
        })
    }

    async fn ask(&mut self, database: &Database, question: &str) -> Result<String> {
        self.turn += 1;
        let (say, end) = database.end_of_answer(self.turn);
        // One that has ended can refuse this and still have said why.
        let _ = self.attached.write_all(format!("{question}\n{say}\n").as_bytes()).await;
        let _ = self.attached.flush().await;
        let (mut heard, mut wrong) = (Vec::new(), Vec::new());
        while let Some(chunk) = exec::next_chunk(&mut self.attached, false).await {
            match chunk[0] {
                exec::STDERR => wrong.extend(&chunk[1..]),
                _ => heard.extend(&chunk[1..]),
            }
            if let Some(answer) = heard.strip_suffix(end.as_bytes()) {
                return Ok(String::from_utf8_lossy(answer).into_owned());
            }
            if heard.len() + wrong.len() > LONGEST {
                break;
            }
        }
        match String::from_utf8_lossy(&wrong).trim() {
            "" => Err(no_answer()),
            wrong => Err(crate::failed::compose(wrong.to_owned())),
        }
    }
}

impl Services {
    pub(super) async fn ask_database<T>(
        &self,
        name: &str,
        database: &Database,
        question: &str,
        read: impl Fn(&str) -> Option<T>,
    ) -> Result<T> {
        let container = self.database_container(name).await.ok_or_else(no_answer)?.id;
        let held = self.askers.open.lock().unwrap().entry(name.to_owned()).or_default().clone();
        let mut held = held.lock().await;
        let ask = async {
            // Taken out, so a session that was given up on halfway is never asked again.
            let mut open = held.take().filter(|asker| asker.container == container);
            loop {
                let reused = open.is_some();
                let mut asker = match open.take() {
                    Some(asker) => asker,
                    None => Asker::open(&self.docker.socket, &container, database).await?,
                };
                let answer = asker.ask(database, question).await;
                match answer.and_then(|answer| read(&answer).ok_or_else(no_answer)) {
                    Ok(answer) => {
                        *held = Some(asker);
                        return Ok(answer);
                    }
                    Err(error) if !reused => return Err(error),
                    Err(_) => {}
                }
            }
        };
        timeout(ANSWERS_WITHIN, ask).await.map_err(|_| no_answer())?
    }

    pub(super) async fn ask_stats(&self, name: &str, database: &Database) -> Result<Stats> {
        let container = self.database_container(name).await.ok_or_else(no_answer)?.id;
        let measured = |sizes: &Sizes| sizes.container == container && sizes.at.elapsed() < SIZES_FOR;
        if self.askers.sizes.lock().unwrap().get(name).is_some_and(measured) {
            let read = |answer: &str| database.parse_stats(answer);
            let mut stats = self.ask_database(name, database, &database.stats_question(false), read).await?;
            if self.askers.sizes.lock().unwrap().get(name).is_some_and(|sizes| sizes.fill(&mut stats)) {
                return Ok(stats);
            }
        }
        let read = |answer: &str| database.parse_stats(answer);
        let stats = self.ask_database(name, database, &database.stats_question(true), read).await?;
        let sizes = Sizes {
            container,
            at: Instant::now(),
            total: stats.size,
            inside: stats.inside.iter().map(|inside| (inside.name.clone(), inside.size)).collect(),
        };
        let mut known = self.askers.sizes.lock().unwrap();
        // Whether a copy may be replaced depends on it being empty, so an empty one is measured every time.
        match database.measures() && !stats.untouched() {
            true => known.insert(name.to_owned(), sizes),
            false => known.remove(name),
        };
        Ok(stats)
    }
}

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, process::Command};

    use axum::{
        Json, Router,
        extract::{Request, State},
        http::StatusCode,
        response::IntoResponse,
        routing::{get, post},
    };
    use hyper_util::rt::TokioIo;
    use innos::store::Store;
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, BufReader};

    use super::*;
    use crate::docker::Docker;

    async fn services(dir: &Path, socket: PathBuf, names: &[&str]) -> Services {
        for name in names {
            std::fs::create_dir_all(dir.join("services").join(name)).unwrap();
        }
        let store = Store::open(&dir.join("innos.db")).await.unwrap();
        Services::new(dir.join("services"), Arc::new(Docker::new(socket)), store, "docker".into())
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("innos-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Each session answers twice, then ends in the middle of its third answer.
    async fn session(State(asked): State<Arc<Mutex<Vec<String>>>>, request: Request) -> impl IntoResponse {
        tokio::spawn(async move {
            let stream = TokioIo::new(hyper::upgrade::on(request).await.unwrap());
            let (input, mut output) = tokio::io::split(stream);
            let mut lines = BufReader::new(input).lines();
            let mut say = async |text: String| {
                let mut framed = vec![1, 0, 0, 0];
                framed.extend((text.len() as u32).to_be_bytes());
                framed.extend(text.as_bytes());
                output.write_all(&framed).await.unwrap();
            };
            let mut answered = 0;
            while let Ok(Some(line)) = lines.next_line().await {
                asked.lock().unwrap().push(line.clone());
                match line.strip_prefix("echo ") {
                    Some(end) => say(format!("{end}\n")).await,
                    None if answered == 2 => return say("role:mas".into()).await,
                    None => {
                        answered += 1;
                        say("role:master\r\nused_memory:5\r\n".into()).await;
                        say("connected_clients:1\r\n".into()).await;
                    }
                }
            }
        });
        (StatusCode::SWITCHING_PROTOCOLS, [("connection", "upgrade"), ("upgrade", "tcp")])
    }

    #[tokio::test]
    async fn keeps_one_session_and_opens_another_when_it_ends() {
        let dir = folder("asking");
        let socket = dir.join("docker.sock");
        let container = |id: &str, project: &str, state: &str| {
            json!({
                "Id": id, "Names": [format!("/{id}")], "Image": "redis", "State": state, "Status": "Up 1 minute",
                "Labels": {
                    "com.docker.compose.project": project, "com.docker.compose.service": "db",
                    crate::databases::LABEL: "redis:8",
                },
            })
        };
        let listed = json!([
            container("other", "innos-other", "running"),
            container("old", "innos-cache", "exited"),
            container("now", "innos-cache", "running"),
        ]);
        let asked = Arc::new(Mutex::new(Vec::new()));
        let opened = asked.clone();
        let make = async move |Json(wanted): Json<Value>| {
            opened.lock().unwrap().push(wanted["Cmd"][2].as_str().unwrap().to_owned());
            (StatusCode::CREATED, Json(json!({ "Id": "one" })))
        };
        let (made_at, started_at) = ("/containers/now/exec", "/exec/one/start");
        let docker = Router::new()
            .route(started_at, post(session))
            .route(made_at, post(make))
            .fallback(get(async move || Json(listed.clone())))
            .with_state(asked.clone());
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move { axum::serve(listener, docker).await });
        let services = services(&dir, socket, &["cache"]).await;
        for _ in 0..3 {
            let (database, stats) = services.database_stats("cache").await.unwrap().unwrap();
            assert_eq!((database.version.as_str(), stats.connections), ("8", 1));
        }
        let asked = asked.lock().unwrap().clone();
        let expected = [
            "exec redis-cli", "info", "echo innos-end-1", "info", "echo innos-end-2", "info",
            "exec redis-cli", "info", "echo innos-end-1",
        ];
        assert_eq!(asked, expected);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn measures_again_when_a_database_is_new() {
        let inside = |name: &str| crate::databases::Inside { name: name.into(), size: 0, owner: None };
        let sizes = Sizes {
            container: "a".into(),
            at: Instant::now(),
            total: 90,
            inside: BTreeMap::from([("app".into(), 70)]),
        };
        let mut stats = Stats { inside: vec![inside("app")], ..Stats::default() };
        assert!(sizes.fill(&mut stats));
        assert_eq!((stats.size, stats.inside[0].size), (90, 70));
        stats.inside.push(inside("shop"));
        assert!(!sizes.fill(&mut stats));
    }

    fn docker(args: &[&str]) -> String {
        let output = Command::new("docker").args(args).output().unwrap();
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    #[tokio::test]
    #[ignore = "starts databases in docker"]
    async fn asks_real_databases() {
        let dir = folder("asking-real");
        let host = docker(&["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]);
        let engines = [
            ("asking-pg", "postgres:18", "postgres:18-alpine", &["POSTGRES_USER=app", "POSTGRES_PASSWORD=x"][..]),
            ("asking-my", "mysql:8.4", "mysql:8.4", &["MYSQL_ROOT_PASSWORD=x"]),
            ("asking-rd", "redis:8", "redis:8-alpine", &["REDISCLI_AUTH="]),
        ];
        let names = engines.map(|(name, ..)| name);
        let services = services(&dir, host.trim_start_matches("unix://").into(), &names).await;
        for (name, label, image, env) in engines {
            docker(&["rm", "--force", name]);
            let labels = [
                format!("com.docker.compose.project=innos-{name}"),
                "com.docker.compose.service=db".into(),
                format!("{}={label}", crate::databases::LABEL),
            ];
            let mut args = vec!["run", "--detach", "--name", name];
            args.extend(labels.iter().flat_map(|label| ["--label", label]));
            args.extend(env.iter().flat_map(|env| ["--env", env]));
            args.push(image);
            docker(&args);
        }
        for name in names {
            let mut stats = Err(no_answer());
            for _ in 0..60 {
                tokio::time::sleep(Duration::from_secs(1)).await;
                stats = services.database_stats(name).await;
                if matches!(stats, Ok(Some(_))) {
                    break;
                }
            }
            let (database, stats) = stats.unwrap().unwrap();
            assert!(stats.size > 0 && stats.max_connections.is_some() && !stats.standby && !stats.fenced, "{name}");
            let id = docker(&["inspect", "--format", "{{.Id}}", name]);
            let sizes = Sizes {
                container: id,
                at: Instant::now(),
                total: 77,
                inside: stats.inside.iter().map(|inside| (inside.name.clone(), 7)).collect(),
            };
            if database.measures() {
                services.askers.sizes.lock().unwrap().insert(name.into(), sizes);
            }
            let started = Instant::now();
            let quick = services.ask_stats(name, &database).await.unwrap();
            println!("{name} answered in {:?}", started.elapsed());
            assert_eq!(quick.size == 77, database.measures(), "{name}");
            let read = |answer: &str| (!answer.is_empty()).then(|| answer.to_owned());
            assert!(services.ask_database(name, &database, "nonsense;", |_| None::<()>).await.is_err());
            services.ask_database(name, &database, &database.stats_question(true), read).await.unwrap();
        }
        assert!(!services.follows("asking-pg").await);
        docker(&["restart", "--time", "5", "asking-pg"]);
        services.docker.note_change();
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(services.database_stats("asking-pg").await.is_ok());
        let kill = "select pg_terminate_backend(pid) from pg_stat_activity where application_name = 'psql' and pid <> pg_backend_pid()";
        docker(&["exec", "asking-pg", "psql", "-U", "app", "-c", kill]);
        assert!(services.database_stats("asking-pg").await.is_ok());
        drop(services);
        tokio::time::sleep(Duration::from_secs(1)).await;
        for name in names {
            let left = docker(&["exec", name, "sh", "-c", "cat /proc/[0-9]*/comm"]);
            assert!(!left.lines().any(|l| matches!(l, "psql" | "mysql" | "redis-cli")), "{name}: {left}");
            docker(&["rm", "--force", name]);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
