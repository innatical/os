use std::{
    ffi::{CStr, CString, c_char, c_int, c_uint, c_void},
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{FromRawFd, IntoRawFd},
        unix::net::UnixStream,
    },
    ptr,
    sync::OnceLock,
};

use innos_shell_protocol::channel::Channel;

type Ptr = *mut c_void;

pub const SCHEME: &CStr = c"innos";
const MAX_HEADER: usize = 64 * 1024;
const SOUP_MESSAGE_HEADERS_RESPONSE: c_int = 1;
const HOP_BY_HOP: [&str; 5] = ["connection", "keep-alive", "transfer-encoding", "host", "content-length"];

unsafe extern "C" {
    fn g_object_ref(object: Ptr) -> Ptr;
    fn g_object_unref(object: Ptr);
    fn g_idle_add(function: Ptr, data: Ptr) -> c_uint;
    fn g_quark_from_static_string(string: *const c_char) -> u32;
    fn g_error_new_literal(domain: u32, code: c_int, message: *const c_char) -> Ptr;
    fn g_error_free(error: Ptr);
    fn g_input_stream_read(stream: Ptr, buffer: Ptr, count: usize, cancellable: Ptr, error: *mut Ptr) -> isize;
    fn g_unix_input_stream_new(fd: c_int, close_fd: c_int) -> Ptr;

    fn webkit_web_context_get_default() -> Ptr;
    fn webkit_web_context_register_uri_scheme(context: Ptr, scheme: *const c_char, callback: Ptr, data: Ptr, destroy: Ptr);
    fn webkit_web_context_get_security_manager(context: Ptr) -> Ptr;
    fn webkit_security_manager_register_uri_scheme_as_secure(manager: Ptr, scheme: *const c_char);
    fn webkit_security_manager_register_uri_scheme_as_cors_enabled(manager: Ptr, scheme: *const c_char);

    fn webkit_uri_scheme_request_get_uri(request: Ptr) -> *const c_char;
    fn webkit_uri_scheme_request_get_http_method(request: Ptr) -> *const c_char;
    fn webkit_uri_scheme_request_get_http_headers(request: Ptr) -> Ptr;
    fn webkit_uri_scheme_request_get_http_body(request: Ptr) -> Ptr;
    fn webkit_uri_scheme_request_finish_with_response(request: Ptr, response: Ptr);
    fn webkit_uri_scheme_request_finish_error(request: Ptr, error: Ptr);
    fn webkit_uri_scheme_response_new(stream: Ptr, length: i64) -> Ptr;
    fn webkit_uri_scheme_response_set_status(response: Ptr, status: c_uint, reason: *const c_char);
    fn webkit_uri_scheme_response_set_content_type(response: Ptr, content_type: *const c_char);
    fn webkit_uri_scheme_response_set_http_headers(response: Ptr, headers: Ptr);

    fn soup_message_headers_new(kind: c_int) -> Ptr;
    fn soup_message_headers_append(headers: Ptr, name: *const c_char, value: *const c_char);
    fn soup_message_headers_foreach(headers: Ptr, function: Ptr, data: Ptr);
}

struct Asked {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

struct Head {
    status: u32,
    reason: String,
    headers: Vec<(String, String)>,
    length: i64,
}

struct Answer {
    request: usize,
    reply: Result<(Head, File), String>,
}

static CHANNEL: OnceLock<Channel> = OnceLock::new();

pub fn register(channel: Option<Channel>) {
    if let Some(channel) = channel {
        let _ = CHANNEL.set(channel);
    }
    unsafe {
        let context = webkit_web_context_get_default();
        webkit_web_context_register_uri_scheme(context, SCHEME.as_ptr(), on_request as *const () as Ptr, ptr::null_mut(), ptr::null_mut());
        let security = webkit_web_context_get_security_manager(context);
        webkit_security_manager_register_uri_scheme_as_secure(security, SCHEME.as_ptr());
        webkit_security_manager_register_uri_scheme_as_cors_enabled(security, SCHEME.as_ptr());
    }
}

unsafe fn text(value: *const c_char) -> String {
    if value.is_null() { String::new() } else { unsafe { CStr::from_ptr(value) }.to_string_lossy().into_owned() }
}

unsafe extern "C" fn on_request(request: Ptr, _data: Ptr) {
    unsafe {
        let uri = text(webkit_uri_scheme_request_get_uri(request));
        let rest = uri.split_once("://").map_or("", |(_, rest)| rest);
        let target = match rest.find('/') {
            Some(at) => rest[at..].split('#').next().unwrap_or("/").to_owned(),
            None => "/".to_owned(),
        };
        let mut method = text(webkit_uri_scheme_request_get_http_method(request));
        if method.is_empty() {
            method = "GET".to_owned();
        }
        let mut headers = Vec::new();
        let soup = webkit_uri_scheme_request_get_http_headers(request);
        if !soup.is_null() {
            soup_message_headers_foreach(soup, collect_header as *const () as Ptr, (&raw mut headers).cast());
        }
        let body = match read_body(webkit_uri_scheme_request_get_http_body(request)) {
            Ok(body) => body,
            Err(e) => return fail(request, &format!("couldn't read the request body: {e}")),
        };
        let asked = Asked { method, target, headers, body };
        g_object_ref(request);
        let request = request as usize;
        std::thread::spawn(move || forward(request, asked));
    }
}

unsafe extern "C" fn collect_header(name: *const c_char, value: *const c_char, data: Ptr) {
    unsafe {
        let headers = &mut *data.cast::<Vec<(String, String)>>();
        headers.push((text(name), text(value)));
    }
}

unsafe fn read_body(stream: Ptr) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    if stream.is_null() {
        return Ok(body);
    }
    let mut chunk = [0u8; 64 * 1024];
    let result = loop {
        let mut error = ptr::null_mut();
        let read = unsafe { g_input_stream_read(stream, chunk.as_mut_ptr().cast(), chunk.len(), ptr::null_mut(), &mut error) };
        match read {
            0 => break Ok(body),
            n if n > 0 => body.extend_from_slice(&chunk[..n as usize]),
            _ => {
                if !error.is_null() {
                    unsafe { g_error_free(error) };
                }
                break Err("stream error".to_owned());
            }
        }
    };
    unsafe { g_object_unref(stream) };
    result
}

fn forward(request: usize, asked: Asked) {
    let mut socket = None;
    let reply = connect(&asked).and_then(|(stream, head, rest)| {
        let (read, write) = pipe().map_err(|e| e.to_string())?;
        socket = Some((stream, rest, write));
        Ok((head, read))
    });
    let failed = reply.is_err();
    let answer = Box::new(Answer { request, reply });
    unsafe { g_idle_add(on_answer as *const () as Ptr, Box::into_raw(answer).cast()) };
    if failed {
        return;
    }
    let Some((mut stream, rest, mut write)) = socket else { return };
    if write.write_all(&rest).is_ok() {
        let _ = io::copy(&mut stream, &mut write);
    }
}

fn connect(asked: &Asked) -> Result<(UnixStream, Head, Vec<u8>), String> {
    let channel = CHANNEL.get().ok_or("this session has no channel to innos")?;
    let mut stream = channel.connect().map_err(|e| format!("innos didn't open a connection: {e}"))?;
    let mut out = format!("{} {} HTTP/1.0\r\nHost: desktop\r\n", asked.method, asked.target);
    for (name, value) in &asked.headers {
        if !HOP_BY_HOP.contains(&name.to_ascii_lowercase().as_str()) {
            out.push_str(&format!("{name}: {value}\r\n"));
        }
    }
    out.push_str(&format!("Content-Length: {}\r\n\r\n", asked.body.len()));
    stream.write_all(out.as_bytes()).map_err(|e| e.to_string())?;
    stream.write_all(&asked.body).map_err(|e| e.to_string())?;

    let mut buffer = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    let end = loop {
        if let Some(at) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            break at;
        }
        if buffer.len() > MAX_HEADER {
            return Err("innos sent too large a header".to_owned());
        }
        match stream.read(&mut chunk).map_err(|e| e.to_string())? {
            0 => return Err("innos closed the connection".to_owned()),
            n => buffer.extend_from_slice(&chunk[..n]),
        }
    };
    let rest = buffer.split_off(end + 4);
    let head = parse_head(&String::from_utf8_lossy(&buffer[..end]))?;
    Ok((stream, head, rest))
}

fn parse_head(text: &str) -> Result<Head, String> {
    let mut lines = text.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let mut parts = status_line.splitn(3, ' ');
    let _version = parts.next();
    let status = parts.next().and_then(|s| s.parse().ok()).ok_or("innos sent a bad status line")?;
    let reason = parts.next().unwrap_or_default().to_owned();
    let mut length = -1;
    let mut headers = Vec::new();
    for line in lines {
        let Some((name, value)) = line.split_once(':') else { continue };
        let (name, value) = (name.trim(), value.trim());
        if name.eq_ignore_ascii_case("content-length") {
            length = value.parse().unwrap_or(-1);
        }
        if !HOP_BY_HOP.contains(&name.to_ascii_lowercase().as_str()) {
            headers.push((name.to_owned(), value.to_owned()));
        }
    }
    Ok(Head { status, reason, headers, length })
}

fn pipe() -> io::Result<(File, File)> {
    let mut fds = [0; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) })
}

unsafe extern "C" fn on_answer(data: Ptr) -> c_int {
    unsafe {
        let answer = Box::from_raw(data.cast::<Answer>());
        let request = answer.request as Ptr;
        match answer.reply {
            Err(message) => fail(request, &message),
            Ok((head, read)) => {
                let stream = g_unix_input_stream_new(read.into_raw_fd(), 1);
                let response = webkit_uri_scheme_response_new(stream, head.length);
                g_object_unref(stream);
                let reason = CString::new(head.reason).unwrap_or_default();
                webkit_uri_scheme_response_set_status(response, head.status, reason.as_ptr());
                let soup = soup_message_headers_new(SOUP_MESSAGE_HEADERS_RESPONSE);
                for (name, value) in &head.headers {
                    let (Ok(name), Ok(value)) = (CString::new(name.as_str()), CString::new(value.as_str())) else { continue };
                    if name.to_bytes().eq_ignore_ascii_case(b"content-type") {
                        webkit_uri_scheme_response_set_content_type(response, value.as_ptr());
                    }
                    soup_message_headers_append(soup, name.as_ptr(), value.as_ptr());
                }
                webkit_uri_scheme_response_set_http_headers(response, soup);
                webkit_uri_scheme_request_finish_with_response(request, response);
                g_object_unref(response);
            }
        }
        g_object_unref(request);
        0
    }
}

unsafe fn fail(request: Ptr, message: &str) {
    eprintln!("innos-shell-view: {message}");
    let message = CString::new(message).unwrap_or_default();
    unsafe {
        let error = g_error_new_literal(g_quark_from_static_string(c"innos-shell-view".as_ptr()), 1, message.as_ptr());
        webkit_uri_scheme_request_finish_error(request, error);
        g_error_free(error);
    }
}
