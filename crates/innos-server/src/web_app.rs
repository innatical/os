//! What phones and browsers need to install the interface as an app.

use axum::{
    Router,
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};

use crate::cluster::host_name;

pub const MANIFEST: &str = "/_innos/app.webmanifest";
const TOUCH_ICON: &str = "/_innos/app-icon-180.png";
const ICON: &str = "/_innos/app-icon-192.png";
const BIG_ICON: &str = "/_innos/app-icon-512.png";
const BACKGROUND: &str = "#0b0c0f";

pub fn routes<S: Clone + Send + Sync + 'static>() -> Router<S> {
    [TOUCH_ICON, ICON, BIG_ICON]
        .into_iter()
        .fold(Router::new().route(MANIFEST, get(async || manifest())), |router, path| {
            router.route(path, get(async move || icon(&Method::GET, path).unwrap_or_else(|| StatusCode::NOT_FOUND.into_response())))
        })
}

/// The icons are the same everywhere, so they're served before anyone signs in. The manifest names the server.
pub fn icon(method: &Method, path: &str) -> Option<Response> {
    let bytes: &'static [u8] = match path {
        _ if method != Method::GET => return None,
        TOUCH_ICON => include_bytes!("../assets/app-icon-180.png"),
        ICON => include_bytes!("../assets/app-icon-192.png"),
        BIG_ICON => include_bytes!("../assets/app-icon-512.png"),
        _ => return None,
    };
    let headers = [
        (header::CONTENT_TYPE, "image/png"),
        (header::CACHE_CONTROL, "public, max-age=86400"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ];
    Some((headers, bytes).into_response())
}

pub fn manifest() -> Response {
    let name = host_name();
    let icon = |src: &str, size: u32, purpose: &str| {
        serde_json::json!({ "src": src, "sizes": format!("{size}x{size}"), "type": "image/png", "purpose": purpose })
    };
    let body = serde_json::json!({
        "id": "/",
        "name": name,
        "short_name": name,
        "description": "Your innaticalOS server",
        "start_url": "/",
        "scope": "/",
        "display": "standalone",
        "background_color": BACKGROUND,
        "theme_color": BACKGROUND,
        "icons": [icon(ICON, 192, "any"), icon(BIG_ICON, 512, "any"), icon(BIG_ICON, 512, "maskable")],
    });
    let headers = [
        (header::CONTENT_TYPE, "application/manifest+json"),
        (header::CACHE_CONTROL, "no-cache"),
    ];
    (headers, body.to_string()).into_response()
}

/// Tags for the page's head. Browsers leave cookies out when they fetch a manifest unless asked.
pub fn head() -> String {
    let name = crate::dav::escape(&host_name());
    format!(
        r#"<meta name="theme-color" content="{BACKGROUND}">
<meta name="mobile-web-app-capable" content="yes">
<meta name="apple-mobile-web-app-capable" content="yes">
<meta name="apple-mobile-web-app-status-bar-style" content="default">
<meta name="apple-mobile-web-app-title" content="{name}">
<link rel="manifest" href="{MANIFEST}" crossorigin="use-credentials">
<link rel="icon" type="image/png" sizes="192x192" href="{ICON}">
<link rel="apple-touch-icon" href="{TOUCH_ICON}">"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_are_the_size_they_say() {
        for (path, size) in [(TOUCH_ICON, 180), (ICON, 192), (BIG_ICON, 512)] {
            let bytes: &[u8] = match path {
                TOUCH_ICON => include_bytes!("../assets/app-icon-180.png"),
                ICON => include_bytes!("../assets/app-icon-192.png"),
                _ => include_bytes!("../assets/app-icon-512.png"),
            };
            let at = |start: usize| u32::from_be_bytes(bytes[start..start + 4].try_into().unwrap());
            assert_eq!((at(16), at(20)), (size, size), "{path}");
            assert!(icon(&Method::GET, path).is_some());
        }
        assert!(icon(&Method::GET, "/_innos/app-icon-1.png").is_none());
        assert!(icon(&Method::POST, ICON).is_none());
    }

    #[tokio::test]
    async fn the_manifest_opens_the_server_as_an_app() {
        let body = axum::body::to_bytes(manifest().into_body(), usize::MAX).await.unwrap();
        let manifest: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(manifest["display"], "standalone");
        assert_eq!(manifest["start_url"], "/");
        assert_eq!(manifest["name"], host_name());
        for listed in manifest["icons"].as_array().unwrap() {
            assert!(icon(&Method::GET, listed["src"].as_str().unwrap()).is_some());
        }
    }
}
