use crate::{color::Color, loose::Folder, theme::Theme};

const RED: u32 = 0xe5484d;
const ORANGE: u32 = 0xf76b15;
const AMBER: u32 = 0xc98a00;
const GREEN: u32 = 0x30a46c;
const TEAL: u32 = 0x12a594;
const BLUE: u32 = 0x0090ff;
const PURPLE: u32 = 0x8e4ec6;
const PINK: u32 = 0xd6409f;

/// The icon for a type of file, and its color unless it's plain.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub glyph: &'static str,
    pub hue: Option<u32>,
    /// What's in the middle of a folder.
    pub symbol: Option<&'static str>,
}

impl Look {
    const fn new(glyph: &'static str, hue: u32) -> Self {
        Self { glyph, hue: Some(hue), symbol: None }
    }

    const fn plain(glyph: &'static str) -> Self {
        Self { glyph, hue: None, symbol: None }
    }

    /// The name of its solid icon, as files and folders aren't outlined like the rest of the interface.
    pub fn icon(&self) -> String {
        match self.symbol {
            Some(symbol) => format!("solid-{}+{symbol}", self.glyph),
            None => format!("solid-{}", self.glyph),
        }
    }

    pub fn color(&self, theme: &Theme) -> Color {
        match self.hue {
            _ if self.glyph == "folder" => theme.primary,
            Some(hue) => Color::hex(hue),
            None => theme.mist,
        }
    }
}

pub fn look(name: &str, kind: &str, mime: &str) -> Look {
    if kind == "folder" {
        return Look { symbol: Folder::at(name).symbol(), ..Look::plain("folder") };
    }
    let name = name.to_ascii_lowercase();
    by_name(&name)
        .or_else(|| name.rsplit_once('.').and_then(|(_, ext)| by_extension(ext)))
        .unwrap_or_else(|| by_mime(mime))
}

fn by_name(name: &str) -> Option<Look> {
    Some(match name {
        "makefile" | "justfile" | "dockerfile" | "containerfile" | "vagrantfile" | "gemfile" | "rakefile" => {
            Look::new("file-code", TEAL)
        }
        ".bashrc" | ".bash_profile" | ".profile" | ".zshrc" | ".zprofile" | ".zshenv" => Look::plain("terminal"),
        "id_rsa" | "id_ed25519" | "id_ecdsa" | "authorized_keys" | "known_hosts" => Look::new("key", AMBER),
        _ if name.starts_with(".env") || name.starts_with(".git") || name == ".editorconfig" => Look::plain("gear"),
        _ => return None,
    })
}

fn by_extension(ext: &str) -> Option<Look> {
    Some(match ext {
        "psd" | "psb" | "ai" | "eps" | "fig" | "sketch" | "xcf" | "kra" | "xd" | "afdesign" | "afphoto" | "indd"
        | "svg" => Look::new("file-vector", PURPLE),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "avif" | "heic" | "heif" | "bmp" | "tif" | "tiff" | "ico"
        | "icns" | "jxl" | "raw" | "dng" | "cr2" | "cr3" | "nef" | "arw" | "raf" | "orf" => {
            Look::new("file-image", PURPLE)
        }
        "mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi" | "wmv" | "flv" | "mpg" | "mpeg" | "m2ts" | "ogv" => {
            Look::new("file-video", RED)
        }
        "srt" | "vtt" | "ass" | "ssa" => Look::plain("closed-captioning"),
        "mp3" | "m4a" | "aac" | "flac" | "wav" | "ogg" | "oga" | "opus" | "aif" | "aiff" | "wma" | "mid" | "midi"
        | "m3u" | "m3u8" => Look::new("file-audio", PINK),

        "pdf" => Look::new("file-pdf", RED),
        "doc" | "docx" | "docm" | "dot" | "dotx" | "odt" | "rtf" | "pages" => Look::new("file-word", BLUE),
        "xls" | "xlsx" | "xlsm" | "xlsb" | "ods" | "numbers" | "csv" | "tsv" => Look::new("file-excel", GREEN),
        "ppt" | "pptx" | "pptm" | "pps" | "ppsx" | "odp" => Look::new("file-powerpoint", ORANGE),
        "epub" | "mobi" | "azw" | "azw3" | "fb2" | "cbz" | "cbr" => Look::new("book", ORANGE),
        "md" | "mdx" | "markdown" | "txt" | "log" | "rst" | "tex" | "org" | "nfo" => Look::plain("file-lines"),

        "json" | "jsonc" | "json5" | "jsonl" | "xml" | "yaml" | "yml" | "toml" | "plist" | "graphql" | "proto" => {
            Look::new("file-brackets-curly", TEAL)
        }
        "js" | "mjs" | "cjs" | "html" | "htm" | "xhtml" | "css" | "scss" | "sass" | "less" | "ts" | "tsx" | "jsx"
        | "vue" | "svelte" | "astro" | "rs" | "py" | "ipynb" | "go" | "c" | "h" | "cc" | "cpp" | "cxx" | "hpp"
        | "cs" | "m" | "mm" | "swift" | "java" | "kt" | "kts" | "scala" | "clj" | "rb" | "php" | "pl" | "lua" | "r"
        | "jl" | "dart" | "ex" | "exs" | "erl" | "hs" | "ml" | "zig" | "nim" | "asm" | "s" | "wgsl" | "glsl"
        | "hlsl" | "metal" | "nix" | "tf" | "hcl" | "gradle" | "cmake" | "gd" | "diff" | "patch" => {
            Look::new("file-code", TEAL)
        }
        "sh" | "bash" | "zsh" | "fish" | "ps1" | "bat" | "cmd" | "command" => Look::plain("terminal"),
        "ini" | "conf" | "cfg" | "config" | "env" | "properties" | "lock" | "service" | "timer" | "socket" | "reg" => {
            Look::plain("gear")
        }
        "db" | "sqlite" | "sqlite3" | "db3" | "sql" | "mdb" | "accdb" | "parquet" | "dump" => {
            Look::new("database", TEAL)
        }

        "zip" | "tar" | "gz" | "tgz" | "bz2" | "tbz" | "xz" | "txz" | "zst" | "lz4" | "7z" | "rar" | "br" | "cab" => {
            Look::new("file-zipper", AMBER)
        }
        "iso" | "img" | "dmg" | "qcow2" | "vmdk" | "vdi" | "vhd" | "vhdx" => Look::plain("compact-disc"),
        "deb" | "rpm" | "pkg" | "flatpak" | "flatpakref" | "appimage" | "snap" | "apk" | "ipa" | "exe" | "msi"
        | "jar" => Look::new("box", AMBER),
        "bin" | "so" | "dll" | "dylib" | "o" | "a" | "wasm" | "sys" | "ko" | "efi" => Look::plain("file-binary"),

        "ttf" | "otf" | "woff" | "woff2" | "ttc" => Look::plain("font"),
        "stl" | "obj" | "fbx" | "glb" | "gltf" | "blend" | "3mf" | "step" | "stp" | "usdz" => Look::new("cube", ORANGE),
        "key" | "pub" | "pem" | "gpg" | "pgp" | "asc" | "ppk" | "kdbx" => Look::new("key", AMBER),
        "crt" | "cer" | "der" | "csr" | "p12" | "pfx" => Look::new("certificate", AMBER),
        "eml" | "msg" | "mbox" => Look::new("envelope", BLUE),
        "ics" => Look::new("calendar", RED),
        "vcf" => Look::new("address-card", BLUE),
        "url" | "webloc" | "desktop" => Look::new("link", BLUE),
        "torrent" => Look::plain("magnet"),
        _ => return None,
    })
}

fn by_mime(mime: &str) -> Look {
    let has = |words: &[&str]| words.iter().any(|w| mime.contains(w));
    match mime.split('/').next() {
        Some("image") => Look::new("file-image", PURPLE),
        Some("video") => Look::new("file-video", RED),
        Some("audio") => Look::new("file-audio", PINK),
        Some("font") => Look::plain("font"),
        _ if mime == "application/pdf" => Look::new("file-pdf", RED),
        _ if has(&["zip", "x-tar", "compressed", "x-7z", "rar"]) => Look::new("file-zipper", AMBER),
        _ if has(&["javascript", "json", "xml", "x-sh", "typescript", "x-python", "rust"]) => {
            Look::new("file-code", TEAL)
        }
        Some("text") => Look::plain("file-lines"),
        _ => Look::plain("file"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_look_like_what_they_are() {
        let glyph = |name: &str, mime: &str| look(name, "file", mime).glyph;
        assert_eq!(glyph("Report.DOCX", ""), "file-word");
        assert_eq!(glyph("backup.tar.gz", "application/gzip"), "file-zipper");
        assert_eq!(glyph("main.ts", "video/vnd.dlna.mpeg-tts"), "file-code");
        assert_eq!(glyph("Dockerfile", ""), "file-code");
        assert_eq!(glyph(".env.local", ""), "gear");
        assert_eq!(glyph("photo", "image/png"), "file-image");
        assert_eq!(glyph("zip", ""), "file");
        assert_eq!(look("old.zip", "folder", "").icon(), "solid-folder");
        assert_eq!(look("Music", "folder", "").icon(), "solid-folder+music");
    }

    #[test]
    fn every_folder_symbol_is_built_in() {
        for folder in ["Desktop", "Documents", "Downloads", "Pictures", "Music", "Videos", "Movies"] {
            let symbol = crate::apps::files::favorites::symbol(&format!("~/{folder}")).unwrap();
            assert!(
                crate::icon_set::has(&format!("solid-{symbol}")),
                "{symbol} isn't in solid.txt or icons.txt"
            );
        }
    }

    #[test]
    fn every_icon_is_built_in() {
        for part in include_str!("looks.rs").split("Look::").skip(1) {
            let Some(glyph) = part
                .split_once("(\"")
                .filter(|(call, _)| matches!(*call, "new" | "plain"))
            else {
                continue;
            };
            let glyph = glyph.1.split('"').next().unwrap();
            assert!(
                crate::icon_set::has(&format!("solid-{glyph}")),
                "{glyph} isn't in solid.txt or icons.txt"
            );
        }
    }
}
