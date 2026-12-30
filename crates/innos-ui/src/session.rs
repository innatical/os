use api::Api;
use gpui::SharedString;

pub type Reauth =
    std::rc::Rc<dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = bool>>>>;

pub type Picked = Vec<(String, Vec<u8>)>;
pub type PickFile = std::rc::Rc<
    dyn Fn(&'static str, bool) -> std::pin::Pin<Box<dyn std::future::Future<Output = Picked>>>,
>;

pub type CompositorRequest = std::rc::Rc<
    dyn Fn(
        Option<u32>,
        serde_json::Value,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<serde_json::Value, String>>>>,
>;

pub type DropListen = std::rc::Rc<dyn Fn(Box<dyn Fn(f32, f32, Picked)>)>;

pub type CompositorListen = std::rc::Rc<dyn Fn(Option<u32>, Box<dyn Fn(serde_json::Value)>)>;

#[derive(Clone, PartialEq, Debug)]
pub enum View {
    Desktop,
    Window { key: String, route: String },
    Frame,
    Install,
}

impl View {
    pub fn from_query(query: &str) -> Self {
        let mut found = std::collections::HashMap::new();
        for pair in query.trim_start_matches('?').split('&').filter(|p| !p.is_empty()) {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            found.entry(decode(name)).or_insert_with(|| decode(value));
        }
        if found.contains_key("install") {
            return View::Install;
        }
        if found.contains_key("frame") {
            return View::Frame;
        }
        if let Some(key) = found.get("window").filter(|k| !k.is_empty()) {
            let route = found.get("route").cloned().unwrap_or_else(|| "/".to_owned());
            return View::Window { key: key.clone(), route };
        }
        View::Desktop
    }
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => out.push(b' '),
            b'%' if index + 2 < bytes.len() => {
                let hex = |b: u8| (b as char).to_digit(16);
                match (hex(bytes[index + 1]), hex(bytes[index + 2])) {
                    (Some(high), Some(low)) => {
                        out.push((high * 16 + low) as u8);
                        index += 2;
                    }
                    _ => out.push(b'%'),
                }
            }
            byte => out.push(byte),
        }
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

pub struct Session {
    pub api: Api,
    pub host: SharedString,
    pub reauth: Option<Reauth>,
    pub pick_file: Option<PickFile>,
    pub reload: Option<std::rc::Rc<dyn Fn()>>,
    pub compositor: Option<CompositorRequest>,
    pub compositor_on: Option<CompositorListen>,
    pub drops: Option<DropListen>,
    pub view: View,
}

impl gpui::Global for Session {}

/// Set when the files are this Mac's own, so its apps can open them.
pub struct ThisMac;

impl gpui::Global for ThisMac {}

pub struct Browser {
    pub go: std::rc::Rc<dyn Fn(&str)>,
    pub code: Option<String>,
    pub innatical_id: Option<Result<(), String>>,
}

/// Colors the page around the canvas, which phones show behind their own status bar.
pub struct PageColor(pub std::rc::Rc<dyn Fn(crate::color::Color)>);

impl gpui::Global for PageColor {}

pub fn innatical_id_return(cx: &mut gpui::App) -> Option<Result<(), String>> {
    if !cx.has_global::<Browser>() {
        return None;
    }
    cx.global_mut::<Browser>().innatical_id.take()
}

impl gpui::Global for Browser {}

pub struct SignOut(pub std::rc::Rc<dyn Fn(&mut gpui::Window, &mut gpui::App)>);

impl gpui::Global for SignOut {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn views_come_from_the_query() {
        assert_eq!(View::from_query(""), View::Desktop);
        assert_eq!(View::from_query("?install"), View::Install);
        assert_eq!(View::from_query("?frame=12"), View::Frame);
        assert_eq!(
            View::from_query("?window=app%2Fnotes&route=%2Fn%2Fa%20b"),
            View::Window { key: "app/notes".into(), route: "/n/a b".into() }
        );
        assert_eq!(View::from_query("?window=files"), View::Window { key: "files".into(), route: "/".into() });
    }

    #[test]
    fn encoding_round_trips() {
        assert_eq!(encode("app/x y#z"), "app%2Fx%20y%23z");
        assert_eq!(decode(&encode("/n/ä?&")), "/n/ä?&");
        assert_eq!(decode("100%"), "100%");
    }
}
