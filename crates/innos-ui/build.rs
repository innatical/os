fn main() {
    innui_icons::Icons::from_file("fa.txt")
        .free_fallback("battery-bolt", "battery-full")
        .free_fallback("bluetooth", "tower-broadcast")
        .free_fallback("browser", "window-maximize")
        .free_fallback("file-binary", "file")
        .free_fallback("file-brackets-curly", "file-code")
        .free_fallback("file-vector", "file-image")
        .free_fallback("grid-2", "table-cells-large")
        .free_fallback("shield-check", "shield-halved")
        .free_fallback("speaker", "volume-high")
        .free_fallback("watch", "clock")
        .free_fallback("wifi-slash", "ban")
        .shrink("bluetooth", 0.75)
        .write()
        .expect("Font Awesome icons");
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let icons = std::fs::read_to_string(out.join("fa_icons.rs")).unwrap();
    std::fs::write(out.join("icons.rs"), roomier(&icons)).unwrap();
}

/// Icons shown beside folders, which fit a square so narrow ones aren't drawn taller than the rest.
const SQUARE: [&str; 5] = ["book", "box", "database", "font", "magnet"];

/// Font Awesome draws some icons up to 36 units past their box, which gpui would cut off.
fn roomier(icons: &str) -> String {
    const ROOM: f32 = 40.;
    let mut parts = icons.split("viewBox=\"");
    let mut all = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let name = all.rsplit("(\"").next().and_then(|line| line.split('"').next()).unwrap_or_default();
        let square = name.starts_with("file") || SQUARE.contains(&name);
        let (viewbox, rest) = part.split_once('"').expect("a closed viewBox");
        let sides: Vec<f32> = viewbox.split(' ').map(|n| n.parse().expect("a number")).collect();
        let [x, y, w, h] = sides[..] else { panic!("viewBox {viewbox}") };
        let side = if square { (h - w).max(0.) / 2. } else { 0. };
        all += &format!("viewBox=\"{} {} {} {}\"{rest}", x - side, y - ROOM, w + 2. * side, h + 2. * ROOM);
    }
    all
}
