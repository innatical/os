#![cfg_attr(target_family = "wasm", no_main)]

#[cfg(target_family = "wasm")]
mod memory;

#[cfg(target_family = "wasm")]
mod web {
    use std::{rc::Rc, sync::Arc};

    use gpui::{App, AppContext, Application, WindowOptions};
    use ui::{Assets, Desktop, Session};

    const TOKEN: &str = "innos-token";

    fn storage() -> Option<web_sys::Storage> {
        web_sys::window()?.local_storage().ok()?
    }

    fn prefs() -> ui::prefs::Prefs {
        let system_dark = web_sys::window()
            .and_then(|w| w.match_media("(prefers-color-scheme: dark)").ok().flatten())
            .is_some_and(|m| m.matches());
        let read = |key: &str| storage().and_then(|s| s.get_item(key).ok().flatten());
        let mode = read(ui::prefs::MODE_KEY)
            .and_then(|m| ui::prefs::Mode::named(&m))
            .unwrap_or(ui::prefs::Mode::Dark);
        let look = read(ui::prefs::LOOK_KEY)
            .and_then(|l| serde_json::from_str(&l).ok())
            .unwrap_or_default();
        ui::prefs::Prefs::new(
            look,
            mode,
            system_dark,
            false,
            std::rc::Rc::new(|key: &str, value: Option<String>| {
                if let Some(storage) = storage() {
                    let _ = match value {
                        Some(value) => storage.set_item(key, &value),
                        None => storage.remove_item(key),
                    };
                }
            }),
        )
        .with_default_accent("graphite")
        .with_sidebar(read(ui::prefs::SIDEBAR_KEY).as_deref())
        .with_deploy(read(ui::prefs::DEPLOY_KEY).as_deref())
    }

    struct Socket {
        socket: web_sys::WebSocket,
        queued: std::cell::RefCell<Vec<Result<Vec<u8>, String>>>,
        _handlers: Vec<wasm_bindgen::closure::Closure<dyn FnMut(web_sys::Event)>>,
    }

    impl Socket {
        fn send(&self, message: Result<Vec<u8>, String>) {
            if self.socket.ready_state() == web_sys::WebSocket::CONNECTING {
                self.queued.borrow_mut().push(message);
                return;
            }
            let _ = match message {
                Ok(bytes) => self.socket.send_with_array_buffer_view(&js_sys::Uint8Array::from(&bytes[..])),
                Err(text) => self.socket.send_with_str(&text),
            };
        }
    }

    impl ui::term::PtyLink for Socket {
        fn write(&self, data: &[u8]) {
            self.send(Ok(data.to_vec()));
        }

        fn resize(&self, cols: u16, rows: u16) {
            self.send(Err(format!(r#"{{"cols":{cols},"rows":{rows}}}"#)));
        }

        fn close(&self) {
            let _ = self.socket.close();
        }
    }

    impl Drop for Socket {
        fn drop(&mut self) {
            let _ = self.socket.close();
        }
    }

    struct Closed;

    impl ui::term::PtyLink for Closed {
        fn write(&self, _: &[u8]) {}
        fn resize(&self, _: u16, _: u16) {}
        fn close(&self) {}
    }

    fn terminals() -> ui::term::Host {
        use ui::term::PtyEvent;
        use wasm_bindgen::{JsCast, closure::Closure};
        ui::term::Host::Remote(Rc::new(|url, events| {
            let Ok(socket) = web_sys::WebSocket::new(&url) else {
                let _ = events.unbounded_send(PtyEvent::Lost("Couldn't connect to the terminal.".into()));
                return Rc::new(Closed);
            };
            socket.set_binary_type(web_sys::BinaryType::Arraybuffer);
            let exited = Rc::new(std::cell::Cell::new(false));
            let on_message = {
                let (events, exited) = (events.clone(), exited.clone());
                Closure::<dyn FnMut(web_sys::Event)>::new(move |event: web_sys::Event| {
                    let Ok(message) = event.dyn_into::<web_sys::MessageEvent>() else { return };
                    let data = message.data();
                    if let Some(text) = data.as_string() {
                        let value = serde_json::from_str::<serde_json::Value>(&text).unwrap_or_default();
                        if let Some(code) = value["exit"].as_i64() {
                            exited.set(true);
                            let _ = events.unbounded_send(PtyEvent::Exit(code as i32));
                        } else if let Some(name) = value["process"].as_str() {
                            let _ = events.unbounded_send(PtyEvent::Process(name.to_owned()));
                        }
                    } else if let Ok(buffer) = data.dyn_into::<js_sys::ArrayBuffer>() {
                        let _ = events.unbounded_send(PtyEvent::Output(js_sys::Uint8Array::new(&buffer).to_vec()));
                    }
                })
            };
            let on_close = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                if !exited.get() {
                    let _ = events.unbounded_send(PtyEvent::Lost("The connection to this terminal closed.".into()));
                }
            });
            socket.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
            socket.set_onclose(Some(on_close.as_ref().unchecked_ref()));
            Rc::new_cyclic(|weak: &std::rc::Weak<Socket>| {
                let weak = weak.clone();
                let on_open = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                    if let Some(link) = weak.upgrade() {
                        for message in link.queued.take() {
                            link.send(message);
                        }
                    }
                });
                socket.set_onopen(Some(on_open.as_ref().unchecked_ref()));
                Socket { socket, queued: Default::default(), _handlers: vec![on_message, on_close, on_open] }
            })
        }))
    }

    fn reauth() -> ui::session::Reauth {
        Rc::new(|| {
            use wasm_bindgen::{JsCast, closure::Closure};
            let (send, receive) = futures::channel::oneshot::channel::<bool>();
            let Some(window) = web_sys::window() else {
                return Box::pin(async { false });
            };
            let (width, height) = (440.0, 600.0);
            let left = window
                .screen_x()
                .ok()
                .and_then(|x| x.as_f64())
                .unwrap_or(0.0)
                + (window
                    .outer_width()
                    .ok()
                    .and_then(|w| w.as_f64())
                    .unwrap_or(width)
                    - width)
                    / 2.0;
            let top = window
                .screen_y()
                .ok()
                .and_then(|y| y.as_f64())
                .unwrap_or(0.0)
                + (window
                    .outer_height()
                    .ok()
                    .and_then(|h| h.as_f64())
                    .unwrap_or(height)
                    - height)
                    / 2.0;
            let features = format!("popup,width={width},height={height},left={left},top={top}");
            let Ok(Some(_)) = window.open_with_url_and_target_and_features(
                "/_innos/confirm",
                "innos-confirm",
                &features,
            ) else {
                return Box::pin(async { false });
            };
            let send = Rc::new(std::cell::RefCell::new(Some(send)));
            let finish = {
                let send = send.clone();
                move |ok: bool| {
                    if let Some(send) = send.borrow_mut().take() {
                        let _ = send.send(ok);
                    }
                }
            };
            let origin = window.location().origin().unwrap_or_default();
            let heard = {
                let finish = finish.clone();
                Closure::<dyn FnMut(web_sys::MessageEvent)>::new(
                    move |event: web_sys::MessageEvent| {
                        if event.origin() == origin
                            && event.data().as_string().as_deref() == Some("innos-confirmed")
                        {
                            finish(true);
                        }
                    },
                )
            };
            let _ =
                window.add_event_listener_with_callback("message", heard.as_ref().unchecked_ref());
            let channel = web_sys::BroadcastChannel::new("innos-confirm").ok();
            if let Some(channel) = &channel {
                channel.set_onmessage(Some(heard.as_ref().unchecked_ref()));
            }
            let later = |finish: Box<dyn FnOnce()>, millis: i32| {
                let callback = Closure::once_into_js(move || finish());
                if let Some(window) = web_sys::window() {
                    let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(
                        callback.unchecked_ref(),
                        millis,
                    );
                }
            };
            let back = {
                let finish = finish.clone();
                Closure::<dyn FnMut()>::new(move || {
                    let finish = finish.clone();
                    later(Box::new(move || finish(false)), 1500);
                })
            };
            let _ = window.add_event_listener_with_callback("focus", back.as_ref().unchecked_ref());
            later(Box::new(move || finish(false)), 10 * 60 * 1000);
            Box::pin(async move {
                let ok = receive.await.unwrap_or(false);
                if let Some(window) = web_sys::window() {
                    let _ = window.remove_event_listener_with_callback(
                        "message",
                        heard.as_ref().unchecked_ref(),
                    );
                    let _ =
                        window.remove_event_listener_with_callback("focus", back.as_ref().unchecked_ref());
                }
                if let Some(channel) = channel {
                    channel.set_onmessage(None);
                    channel.close();
                }
                ok
            })
        })
    }

    fn pick_file() -> ui::session::PickFile {
        Rc::new(|accept, multiple| {
            Box::pin(async move {
                use wasm_bindgen::{JsCast, closure::Closure};
                let Some(document) = web_sys::window().and_then(|w| w.document()) else {
                    return Vec::new();
                };
                let Some(input) = document
                    .create_element("input")
                    .ok()
                    .and_then(|e| e.dyn_into::<web_sys::HtmlInputElement>().ok())
                else {
                    return Vec::new();
                };
                input.set_type("file");
                input.set_accept(accept);
                input.set_multiple(multiple);
                let (send, receive) =
                    futures::channel::oneshot::channel::<Option<web_sys::FileList>>();
                let send = Rc::new(std::cell::RefCell::new(Some(send)));
                let picked = {
                    let send = send.clone();
                    let input = input.clone();
                    Closure::<dyn FnMut()>::new(move || {
                        if let Some(send) = send.borrow_mut().take() {
                            let _ = send.send(input.files());
                        }
                    })
                };
                let cancelled = {
                    let send = send.clone();
                    Closure::<dyn FnMut()>::new(move || {
                        if let Some(send) = send.borrow_mut().take() {
                            let _ = send.send(None);
                        }
                    })
                };
                let _ = input
                    .add_event_listener_with_callback("change", picked.as_ref().unchecked_ref());
                let _ = input
                    .add_event_listener_with_callback("cancel", cancelled.as_ref().unchecked_ref());
                input.click();
                let files = receive.await.ok().flatten();
                drop((picked, cancelled));
                let mut out = Vec::new();
                let Some(files) = files else { return out };
                for i in 0..files.length() {
                    let Some(file) = files.get(i) else { continue };
                    if let Ok(buffer) =
                        wasm_bindgen_futures::JsFuture::from(file.array_buffer()).await
                    {
                        out.push((file.name(), js_sys::Uint8Array::new(&buffer).to_vec()));
                    }
                }
                out
            })
        })
    }

    fn page_color() -> ui::session::PageColor {
        use wasm_bindgen::JsCast;
        let document = web_sys::window().and_then(|w| w.document());
        let page = document
            .as_ref()
            .and_then(|d| d.document_element())
            .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok());
        let theme = document.and_then(|d| d.query_selector("meta[name=theme-color]").ok().flatten());
        let shown = std::cell::Cell::new(None);
        ui::session::PageColor(Rc::new(move |color| {
            if shown.replace(Some(color)) == Some(color) {
                return;
            }
            if let Some(page) = &page {
                let _ = page.style().set_property("--page", &color.css());
            }
            if let Some(theme) = &theme {
                let _ = theme.set_attribute("content", &color.css());
            }
        }))
    }

    fn watch_visibility(cx: &mut App) {
        use futures::StreamExt;
        use wasm_bindgen::{JsCast, closure::Closure};
        let Some(document) = web_sys::window().and_then(|w| w.document()) else {
            return;
        };
        ui::poll::set_visible(!document.hidden(), cx);
        let (send, mut receive) = futures::channel::mpsc::unbounded::<bool>();
        let changed = Closure::<dyn FnMut()>::new({
            let document = document.clone();
            move || {
                let _ = send.unbounded_send(!document.hidden());
            }
        });
        let _ = document
            .add_event_listener_with_callback("visibilitychange", changed.as_ref().unchecked_ref());
        changed.forget();
        cx.spawn(async move |cx| {
            while let Some(visible) = receive.next().await {
                cx.update(|cx| ui::poll::set_visible(visible, cx));
            }
        })
        .detach();
    }

    type Listeners = Rc<std::cell::RefCell<Vec<Box<dyn Fn(f32, f32, ui::session::Picked)>>>>;

    async fn read_file(file: web_sys::File) -> Option<Vec<u8>> {
        let buffer = wasm_bindgen_futures::JsFuture::from(file.array_buffer()).await.ok()?;
        Some(js_sys::Uint8Array::new(&buffer).to_vec())
    }

    async fn file_of(entry: &web_sys::FileSystemFileEntry) -> Option<web_sys::File> {
        use wasm_bindgen::{JsCast, closure::Closure};
        let (send, receive) = futures::channel::oneshot::channel();
        let send = Rc::new(std::cell::RefCell::new(Some(send)));
        let (ok, fail) = (send.clone(), send);
        let found = Closure::once(move |file: wasm_bindgen::JsValue| {
            if let Some(send) = ok.borrow_mut().take() {
                let _ = send.send(file.dyn_into::<web_sys::File>().ok());
            }
        });
        let failed = Closure::once(move |_: wasm_bindgen::JsValue| {
            if let Some(send) = fail.borrow_mut().take() {
                let _ = send.send(None);
            }
        });
        entry.file_with_callback_and_callback(found.as_ref().unchecked_ref(), failed.as_ref().unchecked_ref());
        let file = receive.await.ok().flatten();
        drop((found, failed));
        file
    }

    async fn children_of(entry: &web_sys::FileSystemDirectoryEntry) -> Vec<web_sys::FileSystemEntry> {
        use wasm_bindgen::{JsCast, closure::Closure};
        let reader = entry.create_reader();
        let mut all = Vec::new();
        loop {
            let (send, receive) = futures::channel::oneshot::channel::<Vec<web_sys::FileSystemEntry>>();
            let send = Rc::new(std::cell::RefCell::new(Some(send)));
            let (ok, fail) = (send.clone(), send);
            let found = Closure::once(move |list: wasm_bindgen::JsValue| {
                let batch = js_sys::Array::from(&list).iter().filter_map(|e| e.dyn_into().ok()).collect();
                if let Some(send) = ok.borrow_mut().take() {
                    let _ = send.send(batch);
                }
            });
            let failed = Closure::once(move |_: wasm_bindgen::JsValue| {
                if let Some(send) = fail.borrow_mut().take() {
                    let _ = send.send(Vec::new());
                }
            });
            if reader
                .read_entries_with_callback_and_callback(found.as_ref().unchecked_ref(), failed.as_ref().unchecked_ref())
                .is_err()
            {
                return all;
            }
            let batch = receive.await.unwrap_or_default();
            drop((found, failed));
            if batch.is_empty() {
                return all;
            }
            all.extend(batch);
        }
    }

    async fn walk(roots: Vec<web_sys::FileSystemEntry>) -> ui::session::Picked {
        use wasm_bindgen::JsCast;
        let mut picked = Vec::new();
        let mut queue: Vec<(String, web_sys::FileSystemEntry)> = roots.into_iter().map(|e| (String::new(), e)).collect();
        while let Some((prefix, entry)) = queue.pop() {
            let name = format!("{prefix}{}", entry.name());
            if entry.is_directory() {
                let Ok(dir) = entry.dyn_into::<web_sys::FileSystemDirectoryEntry>() else { continue };
                for child in children_of(&dir).await {
                    queue.push((format!("{name}/"), child));
                }
            } else if let Ok(file) = entry.dyn_into::<web_sys::FileSystemFileEntry>() {
                if let Some(bytes) = match file_of(&file).await {
                    Some(file) => read_file(file).await,
                    None => None,
                } {
                    picked.push((name, bytes));
                }
            }
        }
        picked
    }

    fn drops() -> Option<ui::session::DropListen> {
        use wasm_bindgen::{JsCast, closure::Closure};
        let window = web_sys::window()?;
        let listeners: Listeners = Rc::default();
        let deliver = listeners.clone();
        let on_drop = Closure::<dyn Fn(web_sys::DragEvent)>::new(move |event: web_sys::DragEvent| {
            let Some(data) = event.data_transfer() else { return };
            let (x, y) = (event.client_x() as f32, event.client_y() as f32);
            let items = data.items();
            let entries: Vec<web_sys::FileSystemEntry> = (0..items.length())
                .filter_map(|i| items.get(i))
                .filter(|item| item.kind() == "file")
                .filter_map(|item| item.webkit_get_as_entry().ok().flatten())
                .collect();
            let files: Vec<web_sys::File> = data
                .files()
                .map(|list| (0..list.length()).filter_map(|i| list.get(i)).collect())
                .unwrap_or_default();
            if entries.is_empty() && files.is_empty() {
                return;
            }
            let deliver = deliver.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let picked = if entries.is_empty() {
                    let mut picked = Vec::new();
                    for file in files {
                        let name = file.name();
                        if let Some(bytes) = read_file(file).await {
                            picked.push((name, bytes));
                        }
                    }
                    picked
                } else {
                    walk(entries).await
                };
                if picked.is_empty() {
                    return;
                }
                for listener in deliver.borrow().iter() {
                    listener(x, y, picked.clone());
                }
            });
        });
        window.add_event_listener_with_callback("drop", on_drop.as_ref().unchecked_ref()).ok()?;
        on_drop.forget();
        Some(Rc::new(move |listener| listeners.borrow_mut().push(listener)))
    }

    fn loading() -> Option<web_sys::Element> {
        web_sys::window()?.document()?.get_element_by_id("loading")
    }

    fn reveal(window: &mut gpui::Window) {
        let started = js_sys::Date::now();
        settle(window, started, started, None);
    }

    // The first frames can stall the GPU for most of a second while shaders compile, showing black.
    fn settle(window: &mut gpui::Window, started: f64, last: f64, steady: Option<f64>) {
        window.on_next_frame(move |window, _| {
            let now = js_sys::Date::now();
            let sized = window.viewport_size().width > gpui::px(0.);
            let steady = (sized && now - last < 100.).then(|| steady.unwrap_or(now));
            if steady.is_some_and(|since| now - since >= 200.) || now - started > 10_000. {
                if let Some(loading) = loading() {
                    loading.remove();
                }
            } else {
                settle(window, started, now, steady);
            }
        });
    }

    fn connect_code() -> Option<String> {
        let window = web_sys::window()?;
        let hash = window.location().hash().ok()?;
        let code = hash
            .trim_start_matches('#')
            .split('&')
            .find_map(|pair| pair.strip_prefix("code="))
            .filter(|code| !code.is_empty())?
            .to_owned();
        clear_hash(&window);
        Some(code)
    }

    fn clear_hash(window: &web_sys::Window) {
        let location = window.location();
        let path = format!(
            "{}{}",
            location.pathname().unwrap_or_default(),
            location.search().unwrap_or_default()
        );
        let _ = window
            .history()
            .and_then(|history| history.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(&path)));
    }

    fn innatical_id_return() -> Option<Result<(), String>> {
        let window = web_sys::window()?;
        let hash = window.location().hash().ok()?;
        let hash = hash.trim_start_matches('#');
        let returned = if let Some(token) = hash.strip_prefix("innos-token=").filter(|t| !t.is_empty()) {
            if let Some(storage) = storage() {
                let _ = storage.set_item(TOKEN, token);
            }
            None
        } else if hash == "innatical-id=linked" {
            Some(Ok(()))
        } else if let Some(code) = hash.strip_prefix("innatical-id-error=") {
            Some(Err(code.to_owned()))
        } else {
            return None;
        };
        clear_hash(&window);
        returned
    }

    #[wasm_bindgen::prelude::wasm_bindgen(start)]
    pub fn start() {
        gpui_platform::web_init();
        let location = web_sys::window().map(|w| w.location());
        let agent = web_sys::window()
            .and_then(|w| w.navigator().user_agent().ok())
            .unwrap_or_default();
        ui::set_apple(agent.contains("Mac") || agent.contains("iPhone") || agent.contains("iPad"));
        let origin = location
            .as_ref()
            .and_then(|l| l.origin().ok())
            .unwrap_or_default();
        let view = ui::session::View::from_query(
            &location.as_ref().and_then(|l| l.search().ok()).unwrap_or_default(),
        );
        let innos_scheme = location
            .as_ref()
            .and_then(|l| l.protocol().ok())
            .is_some_and(|p| p == "innos:");
        // The ISO serves the desktop as innos://desktop/ from this machine, so its apps are on localhost.
        let host = if innos_scheme {
            "localhost".to_owned()
        } else {
            location
                .as_ref()
                .and_then(|l| l.hostname().ok())
                .unwrap_or_default()
        };
        let platform = Rc::new(gpui_platform_web::WebPlatform::new(true));
        let http = Arc::new(platform.fetch_http_client());
        Application::with_platform(platform)
            .with_http_client(http)
            .with_assets(Assets)
            .run(move |cx: &mut App| {
                ui::init(cx, prefs()).expect("fonts load");
                let kept = storage().and_then(|s| s.get_item(ui::prefs::WALLPAPER_KEY).ok().flatten());
                ui::prefs::recall_wallpaper(kept.as_deref(), cx);
                watch_visibility(cx);
                cx.set_global(page_color());
                let innatical_id = innatical_id_return();
                let api = api::Api::new(&origin, cx.http_client());
                api.set_token(storage().and_then(|s| s.get_item(TOKEN).ok().flatten()));
                cx.set_global(ui::session::Browser {
                    go: Rc::new(|url| {
                        if let Some(window) = web_sys::window() {
                            let _ = window.location().assign(url);
                        }
                    }),
                    code: connect_code(),
                    innatical_id,
                });
                cx.set_global(Session {
                    api,
                    host: host.into(),
                    reauth: Some(reauth()),
                    pick_file: Some(pick_file()),
                    reload: Some(Rc::new(|| {
                        if let Some(window) = web_sys::window() {
                            let _ = window.location().reload();
                        }
                    })),
                    compositor: None,
                    compositor_on: None,
                    drops: drops(),
                    view,
                });
                cx.set_global(terminals());
                let opened = cx.open_window(WindowOptions::default(), move |window, cx| {
                    reveal(window);
                    cx.new(|cx| {
                        Desktop::new(
                            move |token| {
                                if let Some(storage) = storage() {
                                    let _ = match token {
                                        Some(token) => storage.set_item(TOKEN, &token),
                                        _ => storage.remove_item(TOKEN),
                                    };
                                }
                            },
                            window,
                            cx,
                        )
                    })
                });
                cx.spawn(async move |_| {
                    if let Err(error) = opened.await {
                        web_sys::console::error_1(&format!("{error:?}").into());
                        if let Some(loading) = loading() {
                            loading.set_class_name("failed");
                        }
                    }
                })
                .detach();
            });
    }
}

#[cfg(not(target_family = "wasm"))]
fn main() {}
