//! Tidy Downloads: sort the loose files in ~/Downloads into kind folders. Shows a plan first,
//! never overwrites ("photo 2.jpg"), skips downloads in progress, and can be undone.

use fs_core::{EntryFlags, Kind, read_dir_bulk, unique_name};
use serde::{Deserialize, Serialize};
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// The folders Tidy sorts into, in the order the preview lists them.
pub const TIDY_FOLDERS: [&str; 13] = [
    "PDFs",
    "Documents",
    "Presentations",
    "Spreadsheets",
    "Images",
    "Videos",
    "Audio",
    "3D Models",
    "Code",
    "Fonts",
    "Archives",
    "Installers",
    "Other",
];

/// Files changed this recently may still be downloading.
const SETTLE: Duration = Duration::from_secs(60);
const IN_PROGRESS: [&str; 4] = ["crdownload", "download", "part", "partial"];

/// The Tidy folder for a file. `Kind` decides where it's specific enough; presentations,
/// spreadsheets, 3D models and fonts are told apart by extension.
pub fn folder_for(name: &str, kind: Kind) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "ppt" | "pptx" | "pps" | "ppsx" | "key" | "odp" => return "Presentations",
        "xls" | "xlsx" | "xlsm" | "numbers" | "csv" | "tsv" | "ods" => return "Spreadsheets",
        "stl" | "3mf" | "step" | "stp" | "obj" | "f3d" | "f3z" | "scad" | "gcode" | "bgcode"
        | "iges" | "igs" | "ply" | "fbx" | "blend" => return "3D Models",
        "ttf" | "otf" | "ttc" | "woff" | "woff2" | "dfont" => return "Fonts",
        _ => {}
    }
    match kind {
        Kind::Pdf => "PDFs",
        Kind::Document | Kind::Text => "Documents",
        Kind::Code => "Code",
        Kind::Image => "Images",
        Kind::Video => "Videos",
        Kind::Audio => "Audio",
        Kind::Archive => "Archives",
        Kind::Installer | Kind::Application => "Installers",
        _ => "Other",
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TidyMove {
    pub from: PathBuf,
    pub folder: &'static str,
    pub kind: Kind,
    pub flags: EntryFlags,
    pub size: u64,
    /// Modified stamp at planning time (index format).
    pub mtime: u32,
}

fn in_progress(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| IN_PROGRESS.contains(&ext.to_ascii_lowercase().as_str()))
}

/// What Tidy would move: loose files and packages at the top of `downloads`. Folders, hidden
/// items, cloud-only files and anything still downloading stay put.
pub fn plan_tidy(downloads: &Path, now: SystemTime) -> std::io::Result<Vec<TidyMove>> {
    let listing = read_dir_bulk(downloads).map_err(|e| std::io::Error::other(e.to_string()))?;
    let mut v: Vec<TidyMove> = listing
        .into_iter()
        .filter(|e| {
            !(e.flags.is_hidden()
                || e.flags.is_dataless()
                || e.flags.contains(EntryFlags::SYMLINK)
                || (e.flags.is_dir() && !e.flags.is_package())
                || in_progress(&e.name)
                || now.duration_since(e.modified).is_ok_and(|d| d < SETTLE)
                || e.modified > now)
        })
        .map(|e| TidyMove {
            folder: folder_for(&e.name, e.kind),
            kind: e.kind,
            flags: e.flags,
            size: e.size,
            mtime: index::to_stamp(Some(e.modified)),
            from: e.path,
        })
        .collect();
    v.sort_by(|a, b| a.folder.cmp(b.folder).then_with(|| a.from.cmp(&b.from)));
    Ok(v)
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TidyResult {
    /// (where it was, where it is now)
    pub moved: Vec<(PathBuf, PathBuf)>,
    /// Kind folders this tidy created (removed again by undo if still empty).
    pub created: Vec<PathBuf>,
    pub skipped: Vec<(PathBuf, String)>,
}

/// Rename without ever replacing an existing item.
fn rename_excl(from: &Path, to: &Path) -> std::io::Result<()> {
    let f = CString::new(from.as_os_str().as_bytes()).map_err(std::io::Error::other)?;
    let t = CString::new(to.as_os_str().as_bytes()).map_err(std::io::Error::other)?;
    // SAFETY: two valid NUL-terminated paths.
    if unsafe { libc::renamex_np(f.as_ptr(), t.as_ptr(), libc::RENAME_EXCL) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Move `from` into `dir` under its own name, or "name 2" etc. if that's taken.
fn move_into(from: &Path, dir: &Path) -> std::io::Result<PathBuf> {
    let name = from
        .file_name()
        .ok_or_else(|| std::io::Error::other("no name"))?
        .to_string_lossy()
        .into_owned();
    move_as(from, dir, &name)
}

/// Move `from` into `dir` as `name` (or "name 2" etc. if that's taken), never replacing.
fn move_as(from: &Path, dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    for _ in 0..5 {
        let to = dir.join(unique_name(dir, name));
        match rename_excl(from, &to) {
            Ok(()) => return Ok(to),
            Err(e) if e.raw_os_error() == Some(libc::EEXIST) => continue, // raced; next name
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("no free name"))
}

fn still_as_planned(m: &TidyMove, now: SystemTime) -> Result<(), String> {
    let meta =
        std::fs::symlink_metadata(&m.from).map_err(|_| "it's no longer there".to_string())?;
    if m.flags.is_dir() {
        return if meta.is_dir() {
            Ok(())
        } else {
            Err("it changed since the plan".into())
        };
    }
    let modified = meta.modified().ok();
    if meta.is_dir()
        || meta.len() != m.size
        || index::to_stamp(modified) != m.mtime
        || modified.is_some_and(|t| now.duration_since(t).is_ok_and(|d| d < SETTLE))
    {
        return Err("it changed since the plan".into());
    }
    Ok(())
}

/// Carry out a plan. Each file is re-checked first; nothing is ever overwritten.
pub fn apply_tidy(downloads: &Path, plan: &[TidyMove], now: SystemTime) -> TidyResult {
    let mut r = TidyResult::default();
    for m in plan {
        if let Err(why) = still_as_planned(m, now) {
            r.skipped.push((m.from.clone(), why));
            continue;
        }
        let dir = downloads.join(m.folder);
        if !dir.is_dir() {
            match std::fs::create_dir(&dir) {
                Ok(()) => r.created.push(dir.clone()),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => {
                    r.skipped.push((m.from.clone(), e.to_string()));
                    continue;
                }
            }
        }
        match move_into(&m.from, &dir) {
            Ok(to) => r.moved.push((m.from.clone(), to)),
            Err(e) => r.skipped.push((m.from.clone(), e.to_string())),
        }
    }
    r
}

/// Put everything back (as "name 2" if the old name was taken since), then remove the folders
/// this tidy created if they're empty. Returns problems, if any.
pub fn undo_tidy(r: &TidyResult) -> Vec<String> {
    let mut errors = Vec::new();
    for (from, to) in r.moved.iter().rev() {
        let (Some(dir), Some(name)) = (from.parent(), from.file_name()) else {
            continue;
        };
        // Back under its original name (a name taken since comes back as "name 2").
        if let Err(e) = move_as(to, dir, &name.to_string_lossy()) {
            errors.push(format!("{}: {e}", to.display()));
        }
    }
    for d in &r.created {
        let only_ds_store = std::fs::read_dir(d).is_ok_and(|rd| {
            let names: Vec<_> = rd.flatten().map(|e| e.file_name()).collect();
            names.len() == 1 && names[0] == ".DS_Store"
        });
        if only_ds_store {
            let _ = std::fs::remove_file(d.join(".DS_Store"));
        }
        let _ = std::fs::remove_dir(d); // fails (and keeps it) unless empty
    }
    errors
}
