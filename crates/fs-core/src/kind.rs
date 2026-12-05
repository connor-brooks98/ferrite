use crate::entry::EntryFlags;

/// Broad file kind, used for icons, filters and search chips.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Folder,
    Application,
    Package,
    Image,
    Video,
    Audio,
    Pdf,
    Document,
    Text,
    Code,
    Archive,
    Installer,
    Other,
}

/// Directory extensions Finder treats as a single item (a package), not a folder.
pub(crate) const PACKAGE_EXTENSIONS: &[&str] = &[
    "app",
    "bundle",
    "framework",
    "plugin",
    "kext",
    "appex",
    "xpc",
    "prefpane",
    "saver",
    "qlgenerator",
    "mdimporter",
    "pages",
    "numbers",
    "key",
    "rtfd",
    "photoslibrary",
    "musiclibrary",
    "tvlibrary",
    "imovielibrary",
    "fcpbundle",
    "logicx",
    "band",
    "playground",
    "xcodeproj",
    "xcworkspace",
    "scptd",
    "pkg",
    "mpkg",
    "docset",
    "sparsebundle",
    "photolibrary",
    "lpdf",
    "workflow",
];

pub(crate) fn extension(name: &str) -> Option<String> {
    let dot = name.rfind('.')?;
    if dot == 0 || dot + 1 == name.len() {
        return None;
    }
    Some(name[dot + 1..].to_ascii_lowercase())
}

impl Kind {
    const ALL: [Kind; 13] = [
        Kind::Folder,
        Kind::Application,
        Kind::Package,
        Kind::Image,
        Kind::Video,
        Kind::Audio,
        Kind::Pdf,
        Kind::Document,
        Kind::Text,
        Kind::Code,
        Kind::Archive,
        Kind::Installer,
        Kind::Other,
    ];
    /// Stable one-byte code for compact storage.
    pub fn to_u8(self) -> u8 {
        Self::ALL.iter().position(|k| *k == self).unwrap_or(12) as u8
    }
    pub fn from_u8(v: u8) -> Kind {
        Self::ALL.get(v as usize).copied().unwrap_or(Kind::Other)
    }
}

pub fn kind_for(name: &str, flags: EntryFlags) -> Kind {
    let ext = extension(name);
    let ext = ext.as_deref().unwrap_or("");
    if flags.is_dir() && !flags.is_package() {
        return Kind::Folder;
    }
    if flags.is_package() {
        return match ext {
            "app" => Kind::Application,
            "pages" | "numbers" | "key" | "rtfd" => Kind::Document,
            "pkg" | "mpkg" => Kind::Installer,
            _ => Kind::Package,
        };
    }
    match ext {
        "pdf" => Kind::Pdf,
        "png" | "jpg" | "jpeg" | "heic" | "heif" | "gif" | "tif" | "tiff" | "bmp" | "webp"
        | "svg" | "raw" | "dng" | "cr2" | "cr3" | "nef" | "arw" | "psd" | "ico" | "icns"
        | "avif" => Kind::Image,
        "mov" | "mp4" | "m4v" | "avi" | "mkv" | "webm" | "wmv" | "flv" | "mpg" | "mpeg" | "3gp" => {
            Kind::Video
        }
        "mp3" | "m4a" | "aac" | "wav" | "aif" | "aiff" | "flac" | "ogg" | "opus" | "caf"
        | "alac" | "wma" => Kind::Audio,
        "zip" | "tar" | "gz" | "tgz" | "bz2" | "tbz" | "xz" | "txz" | "7z" | "rar" | "zst"
        | "lz4" | "cpio" => Kind::Archive,
        "dmg" | "pkg" | "mpkg" | "xip" | "iso" => Kind::Installer,
        "doc" | "docx" | "pages" | "numbers" | "key" | "xls" | "xlsx" | "ppt" | "pptx" | "odt"
        | "ods" | "odp" | "epub" | "rtfd" => Kind::Document,
        "txt" | "md" | "markdown" | "rtf" | "csv" | "tsv" | "log" | "text" => Kind::Text,
        "rs" | "py" | "js" | "mjs" | "ts" | "tsx" | "jsx" | "swift" | "c" | "h" | "cc" | "cpp"
        | "hpp" | "m" | "mm" | "java" | "kt" | "go" | "rb" | "php" | "sh" | "zsh" | "bash"
        | "fish" | "pl" | "lua" | "json" | "yaml" | "yml" | "toml" | "xml" | "html" | "htm"
        | "css" | "scss" | "sql" | "cs" | "dart" | "r" | "scala" | "zig" | "vue" | "svelte"
        | "ipynb" | "plist" => Kind::Code,
        _ => Kind::Other,
    }
}
