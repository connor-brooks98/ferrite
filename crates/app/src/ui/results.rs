//! Search results: index rows as browser entries, their Location text, and stale checks.

use super::util::home;
use fs_core::Entry;
use index::{OvEntry, stamp_to_time};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// An index row as the entry the content views show.
pub fn to_entry(e: &OvEntry) -> Entry {
    Entry {
        path: e.path.clone(),
        name: e.name.clone(),
        kind: e.kind,
        flags: e.flags,
        size: if e.flags.is_dir() { 0 } else { e.size },
        alloc_size: e.alloc,
        modified: stamp_to_time(e.mtime).unwrap_or(UNIX_EPOCH),
        created: stamp_to_time(e.ctime).unwrap_or(UNIX_EPOCH),
        added: stamp_to_time(e.added),
        dev: 0,
        inode: 0,
    }
}

/// The folder a result is in, with the home folder shown as "~".
pub fn location_text(p: &Path) -> String {
    let parent = p.parent().unwrap_or(Path::new("/"));
    match parent.strip_prefix(home()) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => parent.display().to_string(),
    }
}

/// Which of `paths` no longer exist (the index can lag a moment behind the disk).
pub fn missing(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .filter(|p| std::fs::symlink_metadata(p).is_err())
        .cloned()
        .collect()
}

/// Entries for arbitrary paths (each parent folder is read once).
pub fn entries_for(paths: &[PathBuf]) -> Vec<Entry> {
    let mut by_dir: std::collections::BTreeMap<PathBuf, Vec<String>> = Default::default();
    for p in paths {
        if let (Some(d), Some(n)) = (p.parent(), p.file_name()) {
            by_dir
                .entry(d.to_path_buf())
                .or_default()
                .push(n.to_string_lossy().into_owned());
        }
    }
    let mut out = Vec::new();
    for (dir, names) in by_dir {
        if let Ok(list) = fs_core::read_dir_bulk(&dir) {
            out.extend(list.into_iter().filter(|e| names.contains(&e.name)));
        }
    }
    out
}

/// Files with a Finder tag, from Spotlight (tags aren't in Ferrite's index: reading an extended
/// attribute per file would multiply scan time, and Spotlight already indexes them).
/// `under` limits the search to one folder (used by background checks).
pub fn tagged(tag: &str, under: Option<&Path>) -> Vec<PathBuf> {
    let q = format!("kMDItemUserTags == '{}'", tag.replace(['\\', '\''], ""));
    let mut cmd = std::process::Command::new("/usr/bin/mdfind");
    if let Some(d) = under {
        cmd.arg("-onlyin").arg(d);
    }
    let Ok(out) = cmd.arg(q).output() else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.is_empty())
        .map(PathBuf::from)
        .collect()
}
