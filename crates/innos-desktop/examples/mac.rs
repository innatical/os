//! Runs one of the desktop's apps on this Mac's own files: `mac <innos-desktop-ui> <args>…`.

#[cfg(target_os = "macos")]
#[tokio::main]
async fn main() -> std::process::ExitCode {
    innos::daemon::main(mac::run).await
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("this only runs on a Mac");
}

#[cfg(target_os = "macos")]
mod mac {
    use std::{
        collections::HashSet,
        env,
        net::TcpListener,
        path::{Path, PathBuf},
        sync::{Arc, Mutex},
        time::Duration,
    };

    use axum::{
        extract::Request,
        http::{Method, StatusCode},
        middleware::{Next, from_fn},
        response::{IntoResponse, Response},
    };
    use innos::{
        api::Extra,
        auth,
        config::Config,
        daemon::{Base, Failure},
        error::AppError,
        files,
        store::Mode,
    };
    use innos_desktop::role;
    use notify::{RecursiveMode, Watcher};
    use tokio::process::Command;

    /// What an app may change here. The rest of the API would act on the Mac itself.
    const WRITABLE: [&str; 5] = ["files", "home", "look", "native", "windows"];

    type Seen = Arc<Mutex<HashSet<PathBuf>>>;

    async fn guard(request: Request, next: Next) -> Response {
        let area = request.uri().path().trim_start_matches("/api/").split('/').next().unwrap_or_default();
        let reads = matches!(*request.method(), Method::GET | Method::HEAD);
        if reads || WRITABLE.contains(&area) {
            next.run(request).await
        } else {
            AppError::Api(StatusCode::FORBIDDEN, "permission_denied").into_response()
        }
    }

    async fn note(seen: Seen, request: Request, next: Next) -> Response {
        if request.method() == Method::GET && request.uri().path() == "/api/files" {
            let path = files::query_values(request.uri().query().unwrap_or_default(), "path")
                .and_then(|paths| paths.into_iter().next())
                .unwrap_or_default();
            if let Ok(folder) = Path::new("/").join(path.trim_start_matches('/')).canonicalize() {
                seen.lock().unwrap().insert(folder);
            }
        }
        next.run(request).await
    }

    fn watch(home: &Path, seen: Seen) -> notify::Result<impl Watcher + use<>> {
        let (send, mut changed) = tokio::sync::mpsc::unbounded_channel();
        let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            let Ok(event) = event else { return };
            let seen = seen.lock().unwrap();
            let shown = |path: &PathBuf| seen.contains(path) || path.parent().is_some_and(|p| seen.contains(p));
            if event.paths.iter().any(shown) {
                let _ = send.send(());
            }
        })?;
        watcher.watch(home, RecursiveMode::Recursive)?;
        let volumes = Path::new("/Volumes");
        if volumes.is_dir() {
            watcher.watch(volumes, RecursiveMode::Recursive)?;
        }
        tokio::spawn(async move {
            while changed.recv().await.is_some() {
                tokio::time::sleep(Duration::from_millis(300)).await;
                while changed.try_recv().is_ok() {}
                innos::changes::emit(&["files"]);
            }
        });
        Ok(watcher)
    }

    pub async fn run(args: Vec<String>) -> Result<(), Failure> {
        let (ui, args) = args.split_first().ok_or("usage: mac <innos-desktop-ui> <args>…")?;
        let home = PathBuf::from(env::var_os("HOME").ok_or("HOME isn't set")?);
        let name = env::var("USER")?;
        let data = home.join("Library/Application Support/innos-mac");
        let mut base = Base::start(Config {
            listen: None,
            control_socket: data.join("control.sock"),
            seat_dir: data.join("seats"),
            data_dir: data,
            ..Config::default()
        })
        .await?;
        base.store.set_mode(Mode::Local).await?;
        let user = match base.store.user_named(&name).await? {
            Some(user) => user,
            None => base.store.create_user(&name, "", auth::ADMIN).await?.ok_or("couldn't make the user")?,
        };
        let server = base.server(Arc::new(role::Desktop::default()));
        let token = server.auth.session_for(&user.id, None).await?;
        let extra = Extra { api: role::routes(server.clone()), ..Extra::default() };

        let seen = Seen::default();
        let _watcher = watch(&home, seen.clone())?;
        base.serve(server.clone(), extra, |_, app| {
            let listener = TcpListener::bind(("127.0.0.1", 0))?;
            listener.set_nonblocking(true)?;
            let url = format!("http://{}", listener.local_addr()?);
            let listener = tokio::net::TcpListener::from_std(listener)?;
            let app = app
                .clone()
                .layer(from_fn(move |request, next| note(seen.clone(), request, next)))
                .layer(from_fn(guard));
            let mut window = Command::new(ui)
                .args(args)
                .env("INNOS_MAC_SERVER", url)
                .env("INNOS_MAC_TOKEN", &token)
                .kill_on_drop(true)
                .spawn()?;
            Ok(Some(Box::pin(async move {
                tokio::select! {
                    _ = axum::serve(listener, app) => {}
                    _ = window.wait() => {}
                }
            })))
        })
        .await?;
        server.auth.logout(&token).await?;
        Ok(())
    }
}
