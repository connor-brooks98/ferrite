//! File kind detection, size limits and shared types for Ferrite's preview pane and viewer.

use std::path::Path;

pub mod archive;
pub mod markdown;
pub mod mesh;
pub mod office;
pub mod table;
pub mod threemf;
pub mod text;
use std::sync::{Arc, atomic::AtomicBool};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeshFormat {
    Stl,
    Obj,
    Ply,
    Gltf,
    ThreeMf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveFormat {
    Zip,
    Tar,
    TarGz,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Image,
    Svg,
    Pdf,
    Markdown,
    Text,
    /// Syntax token, e.g. "rs".
    Code(String),
    Json,
    /// Delimiter byte.
    Csv(u8),
    Office,
    IWork,
    /// RTF: Quick Look draws it formatted (as plain text it would show its markup). Opens in
    /// its default app on double-click.
    RichText,
    Media,
    Mesh(MeshFormat),
    Usdz,
    Archive(ArchiveFormat),
    Font,
    Binary,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("file too large")]
    TooLarge,
    #[error("malformed file: {0}")]
    Malformed(String),
    #[error("cancelled")]
    Cancelled,
    #[error("unsupported")]
    Unsupported,
}

pub type Cancel = Arc<AtomicBool>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub text_bytes: usize,
    pub markdown_bytes: usize,
    pub csv_rows: usize,
    /// Bytes of a CSV file read at most (bounds memory when records are huge or unterminated).
    pub csv_bytes: usize,
    pub triangles: usize,
    pub archive_entries: usize,
    /// Bytes of a tar stream read at most (headers, name records and, for a compressed tar,
    /// the entry data that must be inflated to reach the next header).
    pub archive_bytes: u64,
    /// Bytes of a glTF/GLB file plus its external buffers read at most.
    pub gltf_bytes: u64,
    /// Uncompressed bytes of 3MF model parts parsed at most, across all parts.
    pub model_bytes: u64,
    /// Whether cloud-only (`SF_DATALESS`) files a document refers to (Markdown images, glTF
    /// buffers) may be read, which downloads them. Never on a single click.
    pub read_cloud: bool,
}

impl Limits {
    pub const PANE: Limits = Limits {
        text_bytes: 1 << 20,
        markdown_bytes: 256 << 10,
        csv_rows: 200,
        csv_bytes: 8 << 20,
        triangles: 5_000_000,
        archive_entries: 100_000,
        archive_bytes: 256 << 20,
        gltf_bytes: 16 << 20,
        model_bytes: 256 << 20,
        read_cloud: false,
    };
    pub const VIEWER: Limits = Limits {
        text_bytes: 50 << 20,
        markdown_bytes: 50 << 20,
        csv_rows: 10_000,
        csv_bytes: 64 << 20,
        triangles: 5_000_000,
        archive_entries: 100_000,
        archive_bytes: 4 << 30,
        gltf_bytes: 1 << 30,
        model_bytes: 512 << 20,
        read_cloud: true,
    };
}

/// Extension -> syntax token for source files (lowercase).
const CODE_EXTS: &[&str] = &[
    "rs", "c", "h", "cc", "cpp", "hpp", "m", "mm", "swift", "py", "js", "mjs", "ts", "tsx", "jsx",
    "go", "java", "kt", "rb", "php", "sh", "zsh", "bash", "fish", "lua", "pl", "r", "sql", "html",
    "htm", "css", "scss", "xml", "yaml", "yml", "toml", "ini", "cs", "scala", "zig", "dart", "vue",
    "tex", "diff", "patch",
];

/// Whole file names (lowercase) -> syntax token.
const CODE_NAMES: &[(&str, &str)] = &[
    ("makefile", "make"),
    ("gnumakefile", "make"),
    ("dockerfile", "dockerfile"),
    ("cmakelists.txt", "cmake"),
];

const IMAGE_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "heic", "heif", "tif", "tiff", "bmp", "ico", "icns",
    "avif", "jp2",
];
const MEDIA_EXTS: &[&str] = &[
    "mp4", "m4v", "mov", "mp3", "m4a", "aac", "wav", "aif", "aiff", "flac", "ogg", "opus", "mkv",
    "webm", "avi",
];
const FONT_EXTS: &[&str] = &["ttf", "otf", "ttc", "woff", "woff2"];
const OFFICE_EXTS: &[&str] = &[
    "docx", "pptx", "xlsx", "doc", "ppt", "xls", "odt", "odp", "ods",
];
const IWORK_EXTS: &[&str] = &["pages", "numbers", "key"];
const TEXT_EXTS: &[&str] = &["txt", "log", "text", "cfg", "conf", "env"];

fn is_text_like(k: &Kind) -> bool {
    matches!(
        k,
        Kind::Text | Kind::Markdown | Kind::Code(_) | Kind::Json | Kind::Csv(_) | Kind::Svg
    )
}

fn has_utf16_bom(head: &[u8]) -> bool {
    head.starts_with(&[0xFF, 0xFE]) || head.starts_with(&[0xFE, 0xFF])
}

fn kind_by_name(name: &str) -> Option<Kind> {
    if let Some((_, tok)) = CODE_NAMES.iter().find(|(n, _)| *n == name) {
        return Some(Kind::Code((*tok).to_string()));
    }
    if name.ends_with(".tar.gz") {
        return Some(Kind::Archive(ArchiveFormat::TarGz));
    }
    let ext = Path::new(name).extension()?.to_str()?;
    let ext = ext.to_ascii_lowercase();
    let e = ext.as_str();
    Some(match e {
        "md" | "markdown" => Kind::Markdown,
        "json" => Kind::Json,
        "csv" => Kind::Csv(b','),
        "tsv" => Kind::Csv(b'\t'),
        "svg" => Kind::Svg,
        "pdf" => Kind::Pdf,
        "usdz" => Kind::Usdz,
        "stl" => Kind::Mesh(MeshFormat::Stl),
        "obj" => Kind::Mesh(MeshFormat::Obj),
        "ply" => Kind::Mesh(MeshFormat::Ply),
        "gltf" | "glb" => Kind::Mesh(MeshFormat::Gltf),
        "3mf" => Kind::Mesh(MeshFormat::ThreeMf),
        "rtf" => Kind::RichText,
        "zip" => Kind::Archive(ArchiveFormat::Zip),
        "tar" => Kind::Archive(ArchiveFormat::Tar),
        "tgz" => Kind::Archive(ArchiveFormat::TarGz),
        _ if IMAGE_EXTS.contains(&e) => Kind::Image,
        _ if MEDIA_EXTS.contains(&e) => Kind::Media,
        _ if FONT_EXTS.contains(&e) => Kind::Font,
        _ if OFFICE_EXTS.contains(&e) => Kind::Office,
        _ if IWORK_EXTS.contains(&e) => Kind::IWork,
        _ if TEXT_EXTS.contains(&e) => Kind::Text,
        _ if CODE_EXTS.contains(&e) => Kind::Code(ext),
        _ => return None,
    })
}

/// The kind a file's name alone identifies, or None for a name not in the tables (where
/// `detect` would fall back to sniffing the head).
pub fn kind_from_name(path: &Path) -> Option<Kind> {
    let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
    kind_by_name(&name)
}

/// Classify a file from its name and first bytes (`head` is at most the first 8 KiB).
pub fn detect(path: &Path, head: &[u8]) -> Kind {
    if head.starts_with(b"%PDF") {
        return Kind::Pdf;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let kind = kind_by_name(&name).unwrap_or(Kind::Text);
    if is_text_like(&kind) && !has_utf16_bom(head) && head.contains(&0) {
        return Kind::Binary;
    }
    kind
}

const SF_DATALESS: u32 = 0x4000_0000;

/// Cloud-only: `SF_DATALESS` in `st_flags` (stat never downloads). Background test runs
/// (`FERRITE_BACKGROUND=1`) can mark paths dataless with `FERRITE_TEST_DATALESS`
/// (colon-separated).
pub fn is_dataless(path: &Path, meta: &std::fs::Metadata) -> bool {
    use std::os::macos::fs::MetadataExt;
    if meta.st_flags() & SF_DATALESS != 0 {
        return true;
    }
    if !std::env::var_os("FERRITE_BACKGROUND").is_some_and(|v| v == "1") {
        return false;
    }
    let Some(v) = std::env::var_os("FERRITE_TEST_DATALESS") else {
        return false;
    };
    // A symlink to a marked path is cloud-only too (as its target's flags would say).
    let real = std::fs::canonicalize(path).ok();
    std::env::split_paths(&v)
        .any(|p| p == path || (real.is_some() && std::fs::canonicalize(&p).ok() == real))
}

/// The viewer can open everything except opaque binaries.
pub fn viewer_supports(k: &Kind) -> bool {
    !matches!(k, Kind::Binary)
}

/// Whether double-clicking a file of this kind opens the viewer (otherwise the default app).
pub fn double_click_to_viewer(k: &Kind) -> bool {
    !matches!(
        k,
        Kind::Archive(_) | Kind::IWork | Kind::RichText | Kind::Binary
    )
}

/// Double-click for a file whose name is outside the kind tables (`kind_from_name` gave None)
/// but whose content sniffed as viewable: the viewer only when no app claims the file.
/// Unknown types otherwise open exactly as they did before the viewer (`.command`, `.ics`,
/// `.webloc` keep running, importing, opening).
pub fn sniffed_opens_in_viewer(has_default_app: bool) -> bool {
    !has_default_app
}
