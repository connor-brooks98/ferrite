//! Finder-style naming: "a 2.txt", "untitled folder 2", "a copy.txt".

use crate::error::FsError;
use crate::kind::{PACKAGE_EXTENSIONS, extension};
use std::path::Path;

/// Split a name into (stem, ".ext"). Plain folders keep their whole name as the stem;
/// files and packages split at the last dot.
fn split(dir: &Path, name: &str) -> (String, String) {
    let existing = dir.join(name);
    let ext = extension(name);
    let plain_folder = existing.is_dir()
        && !ext
            .as_deref()
            .is_some_and(|e| PACKAGE_EXTENSIONS.contains(&e));
    match ext {
        Some(_) if !plain_folder => {
            let dot = name.rfind('.').unwrap();
            (name[..dot].to_string(), name[dot..].to_string())
        }
        _ => (name.to_string(), String::new()),
    }
}

/// Strip a trailing " <number>" and return (base, number).
fn strip_counter(stem: &str) -> (&str, Option<u32>) {
    if let Some(sp) = stem.rfind(' ')
        && let Ok(n) = stem[sp + 1..].parse::<u32>()
        && !stem[sp + 1..].starts_with('0')
    {
        return (&stem[..sp], Some(n));
    }
    (stem, None)
}

fn first_free(dir: &Path, base: &str, ext: &str, start: u32) -> String {
    (start..)
        .map(|n| format!("{base} {n}{ext}"))
        .find(|c| !dir.join(c).symlink_metadata().is_ok())
        .expect("unbounded search")
}

/// `name` if nothing in `dir` uses it, otherwise "name 2", "name 3"… before the extension.
pub fn unique_name(dir: &Path, name: &str) -> String {
    if dir.join(name).symlink_metadata().is_err() {
        return name.to_string();
    }
    let (stem, ext) = split(dir, name);
    let (base, n) = strip_counter(&stem);
    first_free(dir, base, &ext, n.map_or(2, |n| n + 1))
}

pub fn untitled_folder_name(dir: &Path) -> String {
    unique_name(dir, "untitled folder")
}

/// "a.txt" → "a copy.txt", then "a copy 2.txt"…
pub fn duplicate_name(dir: &Path, name: &str) -> String {
    let (stem, ext) = split(dir, name);
    let first = format!("{stem} copy{ext}");
    if dir.join(&first).symlink_metadata().is_err() {
        return first;
    }
    first_free(dir, &format!("{stem} copy"), &ext, 2)
}

/// A single path component that macOS will accept: not empty, no "/", not "." or "..",
/// at most 255 bytes of UTF-8. ":" is allowed (Finder shows it as "/" internally).
pub fn validate_name(name: &str) -> Result<(), FsError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\0')
        || name.len() > 255
    {
        return Err(FsError::InvalidName(name.to_string()));
    }
    Ok(())
}
