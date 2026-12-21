use std::{collections::HashMap, fmt::Write, net::SocketAddr};

use crate::node::Node;
use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};

use innos::{
    error::AppError,
    files::{self, Entry, Files, Kind, Replace},
};

pub const PREFIX: &str = "/files";
const MAX_XML: usize = 64 * 1024;
const ALLOW: &str =
    "OPTIONS, GET, HEAD, PUT, DELETE, PROPFIND, PROPPATCH, MKCOL, COPY, MOVE, LOCK, UNLOCK";
const DAV: &str = "DAV:";
const FAILED_SIGN_INS: u32 = 30;

type Prop = (String, String);

enum Want {
    All,
    Names,
    Some(Vec<Prop>),
}

fn status(code: StatusCode) -> Response {
    code.into_response()
}

fn unauthorized() -> Response {
    let mut response = status(StatusCode::UNAUTHORIZED);
    response.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static("Basic realm=\"innaticalOS\", charset=\"UTF-8\""),
    );
    response
}

fn failed(error: &AppError) -> Response {
    let code = match error {
        AppError::Api(_, "file_not_found") => StatusCode::NOT_FOUND,
        AppError::Api(_, "file_exists") => StatusCode::PRECONDITION_FAILED,
        AppError::Api(_, "invalid_path" | "into_itself") => StatusCode::FORBIDDEN,
        AppError::Api(_, "not_a_folder") => StatusCode::CONFLICT,
        AppError::Api(_, "is_a_folder") => StatusCode::METHOD_NOT_ALLOWED,
        AppError::Api(code, _) => *code,
        error => {
            tracing::warn!(%error, "webdav request");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    };
    status(code)
}

fn xml(code: StatusCode, body: String, extra: &[(header::HeaderName, String)]) -> Response {
    let mut response = (code, body).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    for (name, value) in extra {
        if let Ok(value) = HeaderValue::from_str(value) {
            headers.insert(name.clone(), value);
        }
    }
    response
}

pub(crate) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

fn credentials(headers: &HeaderMap) -> Option<(String, String)> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, encoded) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let decoded = String::from_utf8(STANDARD.decode(encoded.trim()).ok()?).ok()?;
    let (user, password) = decoded.split_once(':')?;
    Some((user.to_owned(), password.to_owned()))
}

fn cross_site(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return false;
    };
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
    let origin = origin.to_str().ok();
    let expected = host.map(|host| format!("https://{host}"));
    origin.zip(expected).is_none_or(|(o, e)| o != e)
}

pub fn relative(path: &str) -> Option<String> {
    let rest = path.strip_prefix(PREFIX)?;
    if !(rest.is_empty() || rest.starts_with('/')) {
        return None;
    }
    files::decode(rest, false)
}

fn href(path: &str, folder: bool) -> String {
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let mut out = format!("{PREFIX}/");
    out.push_str(&files::encode(&parts.join("/"), true));
    if folder && !parts.is_empty() {
        out.push('/');
    }
    out
}

fn child(path: &str, name: &str) -> String {
    if path.is_empty() {
        name.to_owned()
    } else {
        format!("{}/{name}", path.trim_end_matches('/'))
    }
}

pub async fn handle(server: Node, client: SocketAddr, request: Request<Body>) -> Response {
    let (parts, body) = request.into_parts();
    let headers = &parts.headers;
    if cross_site(headers) {
        return status(StatusCode::FORBIDDEN);
    }
    if parts.method == Method::OPTIONS {
        return options();
    }
    let key = format!("dav:{}", client.ip());
    if server.limiter.peek(&key, FAILED_SIGN_INS).is_err() {
        return status(StatusCode::TOO_MANY_REQUESTS);
    }
    let Some((user, password)) = credentials(headers) else {
        return unauthorized();
    };
    let user = match crate::access::file_user(server.auth.store(), &user, &password).await {
        Ok(Some(user)) => user,
        Ok(None) => {
            if server.limiter.check(key, FAILED_SIGN_INS).is_err() {
                return status(StatusCode::TOO_MANY_REQUESTS);
            }
            return unauthorized();
        }
        Err(error) => return failed(&error),
    };
    let Some(path) = relative(parts.uri.path()) else {
        return status(StatusCode::NOT_FOUND);
    };
    if files::parts(&path).is_err() {
        return status(StatusCode::FORBIDDEN);
    }
    let files = match innos::api::drive(&server, &user, false).await {
        Ok(files) => files,
        Err(error) => return failed(&error),
    };
    let files = &files;
    let result = match parts.method.as_str() {
        "GET" => get(files, path, headers, false).await,
        "HEAD" => get(files, path, headers, true).await,
        "PUT" => put(files, path, headers, body).await,
        "DELETE" => delete(files, path).await,
        "MKCOL" => mkcol(files, path, body).await,
        "COPY" => transfer(files, path, headers, false).await,
        "MOVE" => transfer(files, path, headers, true).await,
        "PROPFIND" => propfind(files, path, headers, body).await,
        "PROPPATCH" => proppatch(files, path, body).await,
        "LOCK" => lock(files, path, headers, body).await,
        "UNLOCK" => Ok(status(StatusCode::NO_CONTENT)),
        _ => Ok(status(StatusCode::METHOD_NOT_ALLOWED)),
    };
    result.unwrap_or_else(|error| failed(&error))
}

fn options() -> Response {
    let mut response = status(StatusCode::OK);
    let headers = response.headers_mut();
    headers.insert("dav", HeaderValue::from_static("1, 2"));
    headers.insert(header::ALLOW, HeaderValue::from_static(ALLOW));
    headers.insert("ms-author-via", HeaderValue::from_static("DAV"));
    response
}

async fn get(
    files: &Files,
    path: String,
    headers: &HeaderMap,
    head: bool,
) -> Result<Response, AppError> {
    match files.stat(path.clone()).await? {
        None => Ok(status(StatusCode::NOT_FOUND)),
        Some(entry) if entry.kind == Kind::Folder => {
            let text = if head {
                ""
            } else {
                "This is a folder. Connect to it from your computer's file manager.\n"
            };
            Ok(([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response())
        }
        Some(_) => files.respond(path, headers, head).await,
    }
}

async fn put(
    files: &Files,
    path: String,
    headers: &HeaderMap,
    body: Body,
) -> Result<Response, AppError> {
    if headers.contains_key(header::CONTENT_RANGE) {
        return Ok(status(StatusCode::BAD_REQUEST));
    }
    let length = headers
        .get("x-expected-entity-length")
        .or_else(|| headers.get(header::CONTENT_LENGTH))
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    match files.upload(path, body, Replace::Delete, length).await {
        Ok(true) => Ok(status(StatusCode::CREATED)),
        Ok(false) => Ok(status(StatusCode::NO_CONTENT)),
        Err(AppError::Api(_, "file_not_found" | "not_a_folder")) => {
            Ok(status(StatusCode::CONFLICT))
        }
        Err(error) => Err(error),
    }
}

async fn delete(files: &Files, path: String) -> Result<Response, AppError> {
    if files::parts(&path)?.is_empty() {
        return Ok(status(StatusCode::FORBIDDEN));
    }
    files.trash(path).await?;
    Ok(status(StatusCode::NO_CONTENT))
}

async fn read_body(body: Body) -> Result<String, StatusCode> {
    let bytes = axum::body::to_bytes(body, MAX_XML)
        .await
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
    String::from_utf8(bytes.to_vec()).map_err(|_| StatusCode::BAD_REQUEST)
}

async fn mkcol(files: &Files, path: String, body: Body) -> Result<Response, AppError> {
    match read_body(body).await {
        Ok(text) if !text.trim().is_empty() => {
            return Ok(status(StatusCode::UNSUPPORTED_MEDIA_TYPE));
        }
        Ok(_) => {}
        Err(code) => return Ok(status(code)),
    }
    if files::parts(&path)?.is_empty() {
        return Ok(status(StatusCode::METHOD_NOT_ALLOWED));
    }
    match files.create_folder(path).await {
        Ok(()) => Ok(status(StatusCode::CREATED)),
        Err(AppError::Api(_, "file_exists")) => Ok(status(StatusCode::METHOD_NOT_ALLOWED)),
        Err(AppError::Api(_, "file_not_found" | "not_a_folder")) => {
            Ok(status(StatusCode::CONFLICT))
        }
        Err(error) => Err(error),
    }
}

fn destination(headers: &HeaderMap) -> Option<String> {
    let value = headers.get("destination")?.to_str().ok()?;
    let path = match value.split_once("://") {
        Some((_, rest)) => &rest[rest.find('/')?..],
        None => value,
    };
    let path = path.split(['?', '#']).next()?;
    relative(path)
}

async fn transfer(
    files: &Files,
    path: String,
    headers: &HeaderMap,
    moving: bool,
) -> Result<Response, AppError> {
    let Some(to) = destination(headers) else {
        return Ok(status(StatusCode::BAD_REQUEST));
    };
    if files.stat(path.clone()).await?.is_none() {
        return Ok(status(StatusCode::NOT_FOUND));
    }
    if files::parts(&to).is_err() || files::parts(&path)?.is_empty() {
        return Ok(status(StatusCode::FORBIDDEN));
    }
    if files::parts(&to)? == files::parts(&path)? {
        return Ok(status(StatusCode::FORBIDDEN));
    }
    let overwrite = headers
        .get("overwrite")
        .and_then(|v| v.to_str().ok())
        .is_none_or(|v| !v.trim().eq_ignore_ascii_case("f"));
    let replace = if overwrite {
        Replace::Delete
    } else {
        Replace::Never
    };
    let done = if moving {
        files.move_to(path, to, replace).await
    } else {
        files.copy_to(path, to, replace).await
    };
    match done {
        Ok(true) => Ok(status(StatusCode::NO_CONTENT)),
        Ok(false) => Ok(status(StatusCode::CREATED)),
        Err(AppError::Api(_, "file_not_found" | "not_a_folder")) => {
            Ok(status(StatusCode::CONFLICT))
        }
        Err(error) => Err(error),
    }
}

struct Tag {
    ns: String,
    local: String,
    depth: usize,
}

fn attributes(text: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(eq) = rest.find('=') {
        let name = rest[..eq]
            .trim()
            .rsplit(char::is_whitespace)
            .next()
            .unwrap_or("")
            .to_owned();
        let after = rest[eq + 1..].trim_start();
        let Some(quote) = after.chars().next().filter(|c| *c == '"' || *c == '\'') else {
            break;
        };
        let Some(end) = after[1..].find(quote) else {
            break;
        };
        found.push((name, after[1..=end].to_owned()));
        rest = &after[end + 2..];
    }
    found
}

fn tags(body: &str) -> Vec<Tag> {
    let mut out = Vec::new();
    let mut scopes: Vec<HashMap<String, String>> = vec![HashMap::new()];
    let mut rest = body;
    while let Some(open) = rest.find('<') {
        rest = &rest[open + 1..];
        let Some(close) = rest.find('>') else { break };
        let inside = &rest[..close];
        rest = &rest[close + 1..];
        if inside.starts_with('?') || inside.starts_with('!') {
            continue;
        }
        if inside.starts_with('/') {
            if scopes.len() > 1 {
                scopes.pop();
            }
            continue;
        }
        let empty = inside.ends_with('/');
        let inside = inside.trim_end_matches('/');
        let name_end = inside.find(char::is_whitespace).unwrap_or(inside.len());
        let name = &inside[..name_end];
        let mut scope = scopes.last().cloned().unwrap_or_default();
        for (attr, value) in attributes(&inside[name_end..]) {
            if attr == "xmlns" {
                scope.insert(String::new(), value);
            } else if let Some(prefix) = attr.strip_prefix("xmlns:") {
                scope.insert(prefix.to_owned(), value);
            }
        }
        let (prefix, local) = name.split_once(':').unwrap_or(("", name));
        out.push(Tag {
            ns: scope.get(prefix).cloned().unwrap_or_default(),
            local: local.to_owned(),
            depth: scopes.len() - 1,
        });
        if !empty {
            scopes.push(scope);
        }
    }
    out
}

fn requested(body: &str) -> Want {
    let tags = tags(body);
    if tags.iter().any(|t| t.ns == DAV && t.local == "propname") {
        return Want::Names;
    }
    let mut props = Vec::new();
    let mut inside: Option<usize> = None;
    for tag in &tags {
        if let Some(depth) = inside {
            if tag.depth == depth + 1 {
                props.push((tag.ns.clone(), tag.local.clone()));
                continue;
            }
            if tag.depth <= depth {
                inside = None;
            }
        }
        if tag.ns == DAV && tag.local == "prop" {
            inside = Some(tag.depth);
        }
    }
    if props.is_empty() || tags.iter().any(|t| t.ns == DAV && t.local == "allprop") {
        Want::All
    } else {
        Want::Some(props)
    }
}

const LIVE: [&str; 9] = [
    "resourcetype",
    "displayname",
    "getlastmodified",
    "creationdate",
    "getcontentlength",
    "getcontenttype",
    "getetag",
    "supportedlock",
    "lockdiscovery",
];

const QUOTA: [&str; 2] = ["quota-available-bytes", "quota-used-bytes"];

fn live(entry: &Entry, name: &str, quota: Option<&files::Usage>) -> Option<String> {
    let folder = entry.kind == Kind::Folder;
    Some(match name {
        "resourcetype" if folder => "<D:collection/>".into(),
        "resourcetype" => String::new(),
        "displayname" if entry.name.is_empty() => {
            escape(&sysinfo::System::host_name().unwrap_or_else(|| "Files".into()))
        }
        "displayname" => escape(&entry.name),
        "getlastmodified" => files::http_date(entry.modified),
        "creationdate" => files::iso_date(entry.modified),
        "getcontentlength" if !folder => entry.size.to_string(),
        "getcontenttype" if !folder => escape(&entry.mime),
        "getetag" if !folder => escape(&files::etag(entry.size, entry.modified)),
        "supportedlock" => "<D:lockentry><D:lockscope><D:exclusive/></D:lockscope>\
             <D:locktype><D:write/></D:locktype></D:lockentry>"
            .into(),
        "lockdiscovery" => String::new(),
        "quota-available-bytes" if folder => quota?.free.to_string(),
        "quota-used-bytes" if folder => quota?.used.to_string(),
        _ => return None,
    })
}

fn element(ns: &str, local: &str, value: Option<&str>) -> String {
    let open = if ns == DAV {
        format!("D:{local}")
    } else {
        format!("X:{local} xmlns:X=\"{}\"", escape(ns))
    };
    let close = if ns == DAV {
        format!("D:{local}")
    } else {
        format!("X:{local}")
    };
    match value {
        Some(value) if !value.is_empty() => format!("<{open}>{value}</{close}>"),
        _ => format!("<{open}/>"),
    }
}

fn response(path: &str, entry: &Entry, want: &Want, quota: Option<&files::Usage>) -> String {
    let mut found = String::new();
    let mut lost = String::new();
    match want {
        Want::All | Want::Names => {
            for name in LIVE.iter().chain(if quota.is_some() {
                QUOTA.iter()
            } else {
                [].iter()
            }) {
                if let Some(value) = live(entry, name, quota) {
                    let value = matches!(want, Want::All).then_some(value);
                    found.push_str(&element(DAV, name, value.as_deref()));
                }
            }
        }
        Want::Some(props) => {
            for (ns, name) in props {
                let value = (ns == DAV).then(|| live(entry, name, quota)).flatten();
                match value {
                    Some(value) => found.push_str(&element(DAV, name, Some(&value))),
                    None => lost.push_str(&element(ns, name, None)),
                }
            }
        }
    }
    let mut out = format!(
        "<D:response><D:href>{}</D:href>",
        escape(&href(path, entry.kind == Kind::Folder))
    );
    if !found.is_empty() {
        let _ = write!(
            out,
            "<D:propstat><D:prop>{found}</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>"
        );
    }
    if !lost.is_empty() {
        let _ = write!(
            out,
            "<D:propstat><D:prop>{lost}</D:prop><D:status>HTTP/1.1 404 Not Found</D:status></D:propstat>"
        );
    }
    out.push_str("</D:response>");
    out
}

fn multistatus(responses: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:multistatus xmlns:D=\"DAV:\">{responses}</D:multistatus>"
    )
}

fn wants_quota(want: &Want) -> bool {
    match want {
        Want::All | Want::Names => true,
        Want::Some(props) => props
            .iter()
            .any(|(ns, name)| ns == DAV && QUOTA.contains(&name.as_str())),
    }
}

async fn propfind(
    files: &Files,
    path: String,
    headers: &HeaderMap,
    body: Body,
) -> Result<Response, AppError> {
    let text = match read_body(body).await {
        Ok(text) => text,
        Err(code) => return Ok(status(code)),
    };
    let want = requested(&text);
    let Some(entry) = files.stat(path.clone()).await? else {
        return Ok(status(StatusCode::NOT_FOUND));
    };
    let shallow = headers
        .get("depth")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|d| d.trim() == "0");
    let quota = if entry.kind == Kind::Folder && wants_quota(&want) {
        files.usage(path.clone()).await?
    } else {
        None
    };
    let mut out = response(&path, &entry, &want, quota.as_ref());
    if entry.kind == Kind::Folder && !shallow {
        let mut children = files.list(path.clone()).await?;
        children.sort_by(|a, b| a.name.cmp(&b.name));
        for item in &children {
            out.push_str(&response(&child(&path, &item.name), item, &want, None));
        }
    }
    Ok(xml(StatusCode::MULTI_STATUS, multistatus(&out), &[]))
}

async fn proppatch(files: &Files, path: String, body: Body) -> Result<Response, AppError> {
    let text = match read_body(body).await {
        Ok(text) => text,
        Err(code) => return Ok(status(code)),
    };
    let Some(entry) = files.stat(path.clone()).await? else {
        return Ok(status(StatusCode::NOT_FOUND));
    };
    let props = match requested(&text) {
        Want::Some(props) => props,
        _ => Vec::new(),
    };
    let names: String = props
        .iter()
        .map(|(ns, name)| element(ns, name, None))
        .collect();
    let mut out = format!(
        "<D:response><D:href>{}</D:href>",
        escape(&href(&path, entry.kind == Kind::Folder))
    );
    if !names.is_empty() {
        let _ = write!(
            out,
            "<D:propstat><D:prop>{names}</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>"
        );
    }
    out.push_str("</D:response>");
    Ok(xml(StatusCode::MULTI_STATUS, multistatus(&out), &[]))
}

async fn lock(
    files: &Files,
    path: String,
    headers: &HeaderMap,
    body: Body,
) -> Result<Response, AppError> {
    let text = match read_body(body).await {
        Ok(text) => text,
        Err(code) => return Ok(status(code)),
    };
    let existing = headers
        .get("if")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            let start = v.find("<opaquelocktoken:")? + 1;
            let end = start + v[start..].find('>')?;
            Some(v[start..end].to_owned())
        });
    let mut code = StatusCode::OK;
    let entry = files.stat(path.clone()).await?;
    if entry.is_none() {
        if text.trim().is_empty() || files::parts(&path)?.is_empty() {
            return Ok(status(StatusCode::PRECONDITION_FAILED));
        }
        match create_file(files, path.clone()).await {
            Ok(true) => code = StatusCode::CREATED,
            Ok(false) => {}
            Err(AppError::Api(_, "file_not_found" | "not_a_folder")) => {
                return Ok(status(StatusCode::CONFLICT));
            }
            Err(error) => return Err(error),
        }
    }
    let token = existing.unwrap_or_else(|| format!("opaquelocktoken:{}", uuid::Uuid::new_v4()));
    let depth = match headers.get("depth").and_then(|v| v.to_str().ok()) {
        Some("0") => "0",
        _ => "infinity",
    };
    let folder = entry.is_some_and(|e| e.kind == Kind::Folder);
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:prop xmlns:D=\"DAV:\"><D:lockdiscovery><D:activelock>\
         <D:locktype><D:write/></D:locktype><D:lockscope><D:exclusive/></D:lockscope>\
         <D:depth>{depth}</D:depth><D:timeout>Second-3600</D:timeout>\
         <D:locktoken><D:href>{token}</D:href></D:locktoken>\
         <D:lockroot><D:href>{}</D:href></D:lockroot></D:activelock></D:lockdiscovery></D:prop>",
        escape(&href(&path, folder))
    );
    Ok(xml(
        code,
        body,
        &[(
            header::HeaderName::from_static("lock-token"),
            format!("<{token}>"),
        )],
    ))
}

async fn create_file(files: &Files, path: String) -> Result<bool, AppError> {
    files
        .run(move |root, _| {
            let parts = files::parts(&path)?;
            let (parent, name) = files::split_last(&parts)?;
            let dir = files::parent_folder(root, parent, name)?;
            let at = dir.join(name);
            match std::fs::File::options()
                .write(true)
                .create_new(true)
                .open(&at)
            {
                Ok(_) => {
                    files::adopt(&at, &dir, false);
                    Ok(true)
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
                Err(error) => Err(files::io_error(error)),
            }
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_which_properties_were_asked_for() {
        let body = r#"<?xml version="1.0"?>
            <D:propfind xmlns:D="DAV:" xmlns:A="http://apple.com/ns">
              <D:prop><D:getcontentlength/><D:resourcetype/><A:quota/></D:prop>
            </D:propfind>"#;
        let Want::Some(props) = requested(body) else {
            panic!("expected named properties");
        };
        assert_eq!(
            props,
            [
                ("DAV:".into(), "getcontentlength".into()),
                ("DAV:".into(), "resourcetype".into()),
                ("http://apple.com/ns".into(), "quota".into()),
            ]
        );
        assert!(matches!(requested(""), Want::All));
        assert!(matches!(
            requested(r#"<propfind xmlns="DAV:"><allprop/></propfind>"#),
            Want::All
        ));
        assert!(matches!(
            requested(r#"<a:propfind xmlns:a="DAV:"><a:propname/></a:propfind>"#),
            Want::Names
        ));
    }

    #[test]
    fn finds_paths_and_destinations() {
        assert_eq!(relative("/files").as_deref(), Some(""));
        assert_eq!(
            relative("/files/My%20Files/a.txt").as_deref(),
            Some("/My Files/a.txt")
        );
        assert_eq!(relative("/filesx"), None);
        let mut headers = HeaderMap::new();
        headers.insert(
            "destination",
            HeaderValue::from_static("https://adam.innatical.cloud/files/b%20c"),
        );
        assert_eq!(destination(&headers).as_deref(), Some("/b c"));
        assert_eq!(href("Photos/a b", true), "/files/Photos/a%20b/");
        assert_eq!(href("", true), "/files/");
    }
}
