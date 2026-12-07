fn main() {
    for library in ["wpe-webkit-2.0", "wpe-platform-2.0"] {
        pkg_config::Config::new()
            .atleast_version("2.48")
            .probe(library)
            .unwrap_or_else(|e| panic!("{library}: {e}"));
    }
}
