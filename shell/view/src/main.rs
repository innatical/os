use std::{
    collections::HashMap,
    ffi::{CStr, CString, c_char, c_int, c_uint, c_void},
    io::{Read, Write},
    os::{
        fd::{FromRawFd, RawFd},
        unix::net::UnixStream,
    },
    ptr,
};

use serde_json::Value;

mod gpu;
mod scheme;

type Ptr = *mut c_void;

const WORLD: &CStr = c"innos-shell";
const HANDLER: &CStr = c"innos";
const PAGE: &str = include_str!("page.js");
const BRIDGE: &str = include_str!("bridge.js");

const G_IO_IN: c_uint = 1;
const G_IO_ERR: c_uint = 8;
const G_IO_HUP: c_uint = 16;
const INJECT_TOP_FRAME: c_int = 1;
const INJECT_AT_DOCUMENT_START: c_int = 0;

#[repr(C)]
struct Color {
    red: f64,
    green: f64,
    blue: f64,
    alpha: f64,
}

unsafe extern "C" {
    fn g_main_loop_new(context: Ptr, running: c_int) -> Ptr;
    fn g_main_loop_run(main_loop: Ptr);
    fn g_main_loop_quit(main_loop: Ptr);
    fn g_signal_connect_data(instance: Ptr, signal: *const c_char, handler: Ptr, data: Ptr, destroy: Ptr, flags: c_uint) -> u64;
    fn g_unix_fd_add(fd: c_int, condition: c_uint, function: Ptr, data: Ptr) -> c_uint;
    fn g_free(memory: Ptr);
    fn g_object_unref(object: Ptr);

    fn webkit_web_view_new(backend: Ptr) -> Ptr;
    fn webkit_web_view_load_uri(web_view: Ptr, uri: *const c_char);
    fn webkit_web_view_get_settings(web_view: Ptr) -> Ptr;
    fn webkit_settings_set_enable_developer_extras(settings: Ptr, enabled: c_int);
    fn webkit_settings_set_enable_write_console_messages_to_stdout(settings: Ptr, enabled: c_int);
    fn webkit_web_view_set_background_color(web_view: Ptr, color: *const Color);
    fn webkit_web_view_get_user_content_manager(web_view: Ptr) -> Ptr;
    fn webkit_web_view_get_wpe_view(web_view: Ptr) -> Ptr;
    fn webkit_web_view_get_network_session(web_view: Ptr) -> Ptr;
    fn webkit_network_session_allow_tls_certificate_for_host(session: Ptr, certificate: Ptr, host: *const c_char);
    fn g_tls_certificate_new_from_file(file: *const c_char, error: *mut Ptr) -> Ptr;
    fn webkit_web_view_evaluate_javascript(
        web_view: Ptr,
        script: *const c_char,
        length: isize,
        world_name: *const c_char,
        source_uri: *const c_char,
        cancellable: Ptr,
        callback: Ptr,
        data: Ptr,
    );
    fn webkit_user_content_manager_register_script_message_handler_with_reply(
        manager: Ptr,
        name: *const c_char,
        world_name: *const c_char,
    ) -> c_int;
    fn webkit_user_content_manager_add_script(manager: Ptr, script: Ptr);
    fn webkit_user_script_new(
        source: *const c_char,
        injected_frames: c_int,
        injection_time: c_int,
        allow_list: *const *const c_char,
        block_list: *const *const c_char,
    ) -> Ptr;
    fn webkit_user_script_new_for_world(
        source: *const c_char,
        injected_frames: c_int,
        injection_time: c_int,
        world_name: *const c_char,
        allow_list: *const *const c_char,
        block_list: *const *const c_char,
    ) -> Ptr;
    fn webkit_user_script_unref(script: Ptr);
    fn webkit_script_message_reply_ref(reply: Ptr) -> Ptr;
    fn webkit_script_message_reply_unref(reply: Ptr);
    fn webkit_script_message_reply_return_value(reply: Ptr, value: Ptr);
    fn webkit_script_message_reply_return_error_message(reply: Ptr, message: *const c_char);

    fn wpe_view_get_toplevel(view: Ptr) -> Ptr;
    fn wpe_toplevel_fullscreen(toplevel: Ptr) -> c_int;
    fn wpe_toplevel_set_title(toplevel: Ptr, title: *const c_char);
    fn webkit_web_view_get_type() -> usize;
    fn webkit_web_view_get_title(web_view: Ptr) -> *const c_char;
    fn g_object_new(object_type: usize, first_property: *const c_char, ...) -> Ptr;

    fn jsc_value_to_json(value: Ptr, indent: c_uint) -> *mut c_char;
    fn jsc_context_new() -> Ptr;
    fn jsc_value_new_string(context: Ptr, string: *const c_char) -> Ptr;
}

struct Pending {
    reply: Ptr,
}

struct App {
    shell: Ptr,
    windows: HashMap<u32, Ptr>,
    main_loop: Ptr,
    bridge: UnixStream,
    inbox: Vec<u8>,
    seq: u64,
    pending: HashMap<u64, Pending>,
}

struct Handler {
    app: *mut App,
    view: Option<u32>,
}

fn main() {
    // The session's apps run as the same user, so they mustn't be able to ptrace us or read our memory and fds.
    unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) };
    let channel = match innos_shell_protocol::channel::Channel::from_env() {
        Some(Ok(channel)) => Some(channel),
        Some(Err(e)) => {
            eprintln!("innos-shell-view: couldn't use the channel to innos: {e}");
            None
        }
        None => None,
    };
    if gpu::usable() {
        eprintln!("innos-shell-view: drawing with the GPU");
    } else {
        eprintln!("innos-shell-view: no usable GPU, drawing in software");
        if std::path::Path::new("/dev/dri").exists() {
            if let Err(e) = gpu::hide() {
                eprintln!("innos-shell-view: couldn't hide the GPU from WebKit: {e}");
            }
        }
    }
    let url = std::env::args().nth(1).expect("usage: innos-shell-view <url>");
    let fd: RawFd = std::env::var("INNOS_SHELL_FD")
        .ok()
        .and_then(|v| v.parse().ok())
        .expect("INNOS_SHELL_FD must name the bridge socket");
    let url = CString::new(url).expect("url has no NUL bytes");
    unsafe { run(&url, fd, channel) }
}

unsafe fn run(url: &CStr, fd: RawFd, channel: Option<innos_shell_protocol::channel::Channel>) {
    unsafe {
        let app = Box::into_raw(Box::new(App {
            shell: ptr::null_mut(),
            windows: HashMap::new(),
            main_loop: g_main_loop_new(ptr::null_mut(), 0),
            bridge: UnixStream::from_raw_fd(fd),
            inbox: Vec::new(),
            seq: 0,
            pending: HashMap::new(),
        }));
        scheme::register(channel);
        let shell = open(app, None, url);
        (*app).shell = shell;
        let toplevel = wpe_view_get_toplevel(webkit_web_view_get_wpe_view(shell));
        if !toplevel.is_null() {
            wpe_toplevel_fullscreen(toplevel);
        }
        g_unix_fd_add(fd, G_IO_IN | G_IO_HUP | G_IO_ERR, on_bridge as *const () as Ptr, app.cast());
        g_main_loop_run((*app).main_loop);
    }
}

unsafe fn open(app: *mut App, view: Option<u32>, url: &CStr) -> Ptr {
    unsafe {
        let shell = (*app).shell;
        let web_view = if shell.is_null() {
            webkit_web_view_new(ptr::null_mut())
        } else {
            g_object_new(webkit_web_view_get_type(), c"related-view".as_ptr(), shell, ptr::null::<c_char>())
        };
        let settings = webkit_web_view_get_settings(web_view);
        webkit_settings_set_enable_developer_extras(settings, 1);
        if std::env::var_os("INNOS_SHELL_CONSOLE").is_some() {
            webkit_settings_set_enable_write_console_messages_to_stdout(settings, 1);
        }
        webkit_web_view_set_background_color(web_view, &Color { red: 0.0, green: 0.0, blue: 0.0, alpha: 0.0 });
        trust_certificate(web_view);

        let manager = webkit_web_view_get_user_content_manager(web_view);
        add_script(manager, PAGE, None);
        add_script(manager, BRIDGE, Some(WORLD));
        webkit_user_content_manager_register_script_message_handler_with_reply(manager, HANDLER.as_ptr(), WORLD.as_ptr());
        let handler = Box::into_raw(Box::new(Handler { app, view })).cast();
        let signal = c"script-message-with-reply-received::innos";
        g_signal_connect_data(manager, signal.as_ptr(), on_message as *const () as Ptr, handler, ptr::null_mut(), 0);
        if view.is_some() {
            g_signal_connect_data(web_view, c"notify::title".as_ptr(), on_title as *const () as Ptr, ptr::null_mut(), ptr::null_mut(), 0);
        }
        webkit_web_view_load_uri(web_view, url.as_ptr());
        web_view
    }
}

unsafe extern "C" fn on_title(web_view: Ptr, _spec: Ptr, _data: Ptr) {
    unsafe {
        let title = webkit_web_view_get_title(web_view);
        let toplevel = wpe_view_get_toplevel(webkit_web_view_get_wpe_view(web_view));
        if !title.is_null() && !toplevel.is_null() {
            wpe_toplevel_set_title(toplevel, title);
        }
    }
}

fn trust_certificate(web_view: Ptr) {
    let Ok(spec) = std::env::var("INNOS_SHELL_TRUST") else { return };
    let Some((host, path)) = spec.split_once('=') else {
        eprintln!("innos-shell-view: INNOS_SHELL_TRUST should be <host>=<certificate file>");
        return;
    };
    let (Ok(host), Ok(path)) = (CString::new(host), CString::new(path)) else { return };
    unsafe {
        let mut error = ptr::null_mut();
        let certificate = g_tls_certificate_new_from_file(path.as_ptr(), &mut error);
        if certificate.is_null() {
            eprintln!("innos-shell-view: couldn't read the certificate in INNOS_SHELL_TRUST");
            return;
        }
        let session = webkit_web_view_get_network_session(web_view);
        webkit_network_session_allow_tls_certificate_for_host(session, certificate, host.as_ptr());
        g_object_unref(certificate);
    }
}

unsafe fn add_script(manager: Ptr, source: &str, world: Option<&CStr>) {
    let source = CString::new(source).expect("script has no NUL bytes");
    unsafe {
        let script = match world {
            Some(world) => webkit_user_script_new_for_world(
                source.as_ptr(),
                INJECT_TOP_FRAME,
                INJECT_AT_DOCUMENT_START,
                world.as_ptr(),
                ptr::null(),
                ptr::null(),
            ),
            None => webkit_user_script_new(
                source.as_ptr(),
                INJECT_TOP_FRAME,
                INJECT_AT_DOCUMENT_START,
                ptr::null(),
                ptr::null(),
            ),
        };
        webkit_user_content_manager_add_script(manager, script);
        webkit_user_script_unref(script);
    }
}

unsafe extern "C" fn on_message(_manager: Ptr, value: Ptr, reply: Ptr, data: Ptr) -> c_int {
    unsafe {
        let handler = &*data.cast::<Handler>();
        let app = &mut *handler.app;
        let json = jsc_value_to_json(value, 0);
        if json.is_null() {
            webkit_script_message_reply_return_error_message(reply, c"message is not JSON".as_ptr());
            return 1;
        }
        let body = CStr::from_ptr(json).to_string_lossy().into_owned();
        g_free(json.cast());

        app.seq += 1;
        let view = handler.view.map_or_else(|| "null".to_owned(), |id| id.to_string());
        let line = format!("{{\"seq\":{},\"view\":{view},\"body\":{body}}}\n", app.seq);
        if let Err(e) = app.bridge.write_all(line.as_bytes()) {
            let message = CString::new(format!("compositor unreachable: {e}")).unwrap();
            webkit_script_message_reply_return_error_message(reply, message.as_ptr());
            return 1;
        }
        let pending = Pending {
            reply: webkit_script_message_reply_ref(reply),
        };
        app.pending.insert(app.seq, pending);
        1
    }
}

unsafe extern "C" fn on_bridge(_fd: c_int, _condition: c_uint, data: Ptr) -> c_int {
    unsafe {
        let app = data.cast::<App>();
        let mut buf = [0; 16 * 1024];
        match (*app).bridge.read(&mut buf) {
            Ok(0) | Err(_) => {
                g_main_loop_quit((*app).main_loop);
                return 0;
            }
            Ok(n) => (*app).inbox.extend_from_slice(&buf[..n]),
        }
        while let Some(end) = (*app).inbox.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = (*app).inbox.drain(..=end).collect();
            match serde_json::from_slice::<Value>(&line) {
                Ok(message) => deliver(app, message),
                Err(e) => eprintln!("innos-shell-view: bad message from compositor: {e}"),
            }
        }
        1
    }
}

unsafe fn deliver(app: *mut App, mut message: Value) {
    unsafe {
        if let Some(command) = message.get("command") {
            let id = command.get("id").and_then(Value::as_u64).map(|id| id as u32);
            match (command.get("type").and_then(Value::as_str), id) {
                (Some("open"), Some(id)) => {
                    let url = command.get("url").and_then(Value::as_str).unwrap_or("about:blank");
                    let Ok(url) = CString::new(url) else { return };
                    let web_view = open(app, Some(id), &url);
                    (*app).windows.insert(id, web_view);
                }
                (Some("close"), Some(id)) => {
                    if let Some(web_view) = (*app).windows.remove(&id) {
                        g_object_unref(web_view);
                    }
                }
                _ => eprintln!("innos-shell-view: unknown command {command}"),
            }
            return;
        }
        if let Some(event) = message.get("event") {
            let targets: Vec<Ptr> = match message.get("view").and_then(Value::as_u64) {
                Some(id) => (*app).windows.get(&(id as u32)).copied().into_iter().collect(),
                None => vec![(*app).shell],
            };
            let detail = serde_json::to_string(&event.to_string()).unwrap();
            let script = format!("document.dispatchEvent(new CustomEvent('innos-shell-event',{{detail:{detail}}}))");
            let script = CString::new(script).unwrap();
            for web_view in targets.into_iter().filter(|v| !v.is_null()) {
                webkit_web_view_evaluate_javascript(
                    web_view,
                    script.as_ptr(),
                    -1,
                    WORLD.as_ptr(),
                    ptr::null(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
            }
            return;
        }
        let Some(pending) = message.get("seq").and_then(Value::as_u64).and_then(|seq| (*app).pending.remove(&seq)) else {
            return;
        };
        match message.get_mut("error").map(Value::take) {
            Some(error) => {
                let text = CString::new(error.as_str().unwrap_or("request failed")).unwrap_or_default();
                webkit_script_message_reply_return_error_message(pending.reply, text.as_ptr());
            }
            None => {
                // Sent as a JSON string from a fresh context: the request's context can be gone by the time a slow reply arrives.
                let ok = message.get("ok").cloned().unwrap_or(Value::Null).to_string();
                let ok = CString::new(ok).unwrap();
                let context = jsc_context_new();
                let value = jsc_value_new_string(context, ok.as_ptr());
                webkit_script_message_reply_return_value(pending.reply, value);
                g_object_unref(value);
                g_object_unref(context);
            }
        }
        webkit_script_message_reply_unref(pending.reply);
    }
}
