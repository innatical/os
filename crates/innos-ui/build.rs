fn main() {
    innui_icons::Icons::from_file("fa.txt")
        .free_fallback("battery-bolt", "battery-full")
        .free_fallback("bluetooth", "tower-broadcast")
        .free_fallback("browser", "window-maximize")
        .free_fallback("grid-2", "table-cells-large")
        .free_fallback("shield-check", "shield-halved")
        .free_fallback("speaker", "volume-high")
        .free_fallback("watch", "clock")
        .free_fallback("wifi-slash", "ban")
        .shrink("bluetooth", 0.75)
        .write()
        .expect("Font Awesome icons");
}
