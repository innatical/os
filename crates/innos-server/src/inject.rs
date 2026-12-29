use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, Method, Request, Response, header},
};
use futures_util::{StreamExt, stream};
use hyper::body::Bytes;

const LOOK_IN: usize = 64 * 1024;

pub fn is_load<B>(request: &Request<B>) -> bool {
    let text = |name: &str| request.headers().get(name).and_then(|v| v.to_str().ok());
    let page = match text("sec-fetch-dest") {
        Some(kind) => matches!(kind, "document" | "iframe" | "frame"),
        None => text("accept").is_some_and(|kinds| kinds.contains("text/html")),
    };
    request.method() == Method::GET && page
}

pub fn ask_plainly(headers: &mut HeaderMap) {
    headers.insert(
        header::ACCEPT_ENCODING,
        HeaderValue::from_static("identity"),
    );
    for name in [
        header::IF_NONE_MATCH,
        header::IF_MODIFIED_SINCE,
        header::RANGE,
        header::IF_RANGE,
    ] {
        headers.remove(name);
    }
}

fn after_tag(page: &[u8], tag: &[u8]) -> Option<usize> {
    let at = page.windows(tag.len() + 1).position(|part| {
        let (name, next) = part.split_at(tag.len());
        name.eq_ignore_ascii_case(tag) && (next[0] == b'>' || next[0].is_ascii_whitespace())
    })?;
    let end = page[at..].iter().position(|byte| *byte == b'>')?;
    Some(at + end + 1)
}

fn is_plain_page(headers: &HeaderMap) -> bool {
    let text = |name| {
        let value: Option<&HeaderValue> = headers.get(name);
        value.and_then(|v| v.to_str().ok()).unwrap_or_default()
    };
    let kind = text(header::CONTENT_TYPE).to_ascii_lowercase();
    kind.starts_with("text/html") && matches!(text(header::CONTENT_ENCODING), "" | "identity")
}

fn place(start: &[u8], whole: bool) -> Option<usize> {
    after_tag(start, b"<head")
        .or_else(|| after_tag(start, b"<html"))
        .or_else(|| whole.then(|| after_tag(start, b"<!doctype").unwrap_or(0)))
}

pub async fn with_scripts(response: Response<Body>, tags: &str) -> Response<Body> {
    if !is_plain_page(response.headers()) {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let mut body = body.into_data_stream();
    let mut start = Vec::new();
    let mut broken = None;
    let mut ended = false;
    while after_tag(&start, b"<head").is_none() && start.len() < LOOK_IN {
        match body.next().await {
            Some(Ok(chunk)) => start.extend_from_slice(&chunk),
            Some(Err(error)) => {
                broken = Some(error);
                break;
            }
            None => {
                ended = true;
                break;
            }
        }
    }
    let whole = ended || start.len() >= LOOK_IN;
    if let Some(at) = place(&start, whole) {
        start.splice(at..at, tags.bytes());
        for name in [header::CONTENT_LENGTH, header::ETAG, header::LAST_MODIFIED] {
            parts.headers.remove(name);
        }
    }
    let first = stream::iter(
        [Some(Ok(Bytes::from(start))), broken.map(Err)]
            .into_iter()
            .flatten(),
    );
    Response::from_parts(parts, Body::from_stream(first.chain(body)))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn scripted(kind: &str, chunks: &'static [&'static str]) -> String {
        let chunks = stream::iter(chunks.iter().map(|c| Ok::<_, std::io::Error>(*c)));
        let response = Response::builder()
            .header(header::CONTENT_TYPE, kind)
            .body(Body::from_stream(chunks))
            .unwrap();
        let body = with_scripts(response, "<script>s</script>")
            .await
            .into_body();
        let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    #[tokio::test]
    async fn the_scripts_go_first_in_pages_only() {
        let script = "<script>s</script>";
        assert_eq!(
            scripted(
                "text/html; charset=utf-8",
                &["<!doctype html><HE", "AD lang=a><title>x"]
            )
            .await,
            format!("<!doctype html><HEAD lang=a>{script}<title>x")
        );
        assert_eq!(
            scripted("text/html", &["<html><header>hi</header>"]).await,
            format!("<html>{script}<header>hi</header>")
        );
        assert_eq!(
            scripted("text/html", &["<!DOCTYPE html><p>bare"]).await,
            format!("<!DOCTYPE html>{script}<p>bare")
        );
        assert_eq!(
            scripted("text/html", &["just text"]).await,
            format!("{script}just text")
        );
        assert_eq!(scripted("text/plain", &["<head>"]).await, "<head>");
    }
}
