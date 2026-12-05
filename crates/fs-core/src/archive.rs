//! Compress and Expand, Finder-compatible (the same `ditto` invocation Finder uses).

use crate::error::FsError;
use crate::names::unique_name;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn ditto(args: &[&std::ffi::OsStr]) -> Result<(), FsError> {
    let out = Command::new("/usr/bin/ditto")
        .args(args)
        .output()
        .map_err(FsError::Io)?;
    if !out.status.success() {
        return Err(FsError::Io(std::io::Error::other(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        )));
    }
    Ok(())
}

/// A hidden scratch folder next to `parent`'s items, removed when dropped.
struct Staging(PathBuf);
impl Staging {
    fn new(parent: &Path) -> Result<Self, FsError> {
        let p = parent.join(unique_name(
            parent,
            &format!(".ferrite-staging-{}", std::process::id()),
        ));
        fs::create_dir(&p).map_err(|e| FsError::from_io(e, parent))?;
        Ok(Self(p))
    }
}
impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// One item → "<name>.zip"; several → "Archive.zip". Placed in the first item's folder and
/// never overwriting ("Archive 2.zip").
pub fn compress(items: &[PathBuf]) -> Result<PathBuf, FsError> {
    let first = items
        .first()
        .ok_or_else(|| FsError::InvalidName("nothing to compress".into()))?;
    let parent = first
        .parent()
        .ok_or_else(|| FsError::NotFound(first.clone()))?;
    if items.len() == 1 {
        let name = first.file_name().unwrap().to_string_lossy();
        let zip = parent.join(unique_name(parent, &format!("{name}.zip")));
        ditto(&[
            "-c".as_ref(),
            "-k".as_ref(),
            "--sequesterRsrc".as_ref(),
            "--keepParent".as_ref(),
            first.as_os_str(),
            zip.as_os_str(),
        ])?;
        return Ok(zip);
    }
    let zip = parent.join(unique_name(parent, "Archive.zip"));
    let staging = Staging::new(parent)?;
    let folder = staging.0.join("Archive");
    fs::create_dir(&folder).map_err(|e| FsError::from_io(e, &folder))?;
    for it in items {
        // Clones are instant on APFS and take no extra space.
        ditto(&[
            it.as_os_str(),
            folder.join(it.file_name().unwrap()).as_os_str(),
        ])?;
    }
    ditto(&[
        "-c".as_ref(),
        "-k".as_ref(),
        "--sequesterRsrc".as_ref(),
        "--keepParent".as_ref(),
        folder.as_os_str(),
        zip.as_os_str(),
    ])?;
    Ok(zip)
}

/// Expand a zip next to itself. A single top-level item keeps its name ("X", or "X 2" if
/// taken); several top-level items go into a folder named after the zip.
pub fn expand(zip: &Path) -> Result<PathBuf, FsError> {
    let parent = zip
        .parent()
        .ok_or_else(|| FsError::NotFound(zip.to_path_buf()))?;
    let staging = Staging::new(parent)?;
    ditto(&[
        "-x".as_ref(),
        "-k".as_ref(),
        zip.as_os_str(),
        staging.0.as_os_str(),
    ])?;
    let top: Vec<_> = fs::read_dir(&staging.0)
        .map_err(|e| FsError::from_io(e, &staging.0))?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name() != "__MACOSX")
        .collect();
    let (src, name) = if top.len() == 1 {
        (
            top[0].path(),
            top[0].file_name().to_string_lossy().into_owned(),
        )
    } else {
        let stem = zip
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        (staging.0.clone(), stem)
    };
    let dest = parent.join(unique_name(parent, &name));
    fs::rename(&src, &dest).map_err(|e| FsError::from_io(e, &src))?;
    if src == staging.0 {
        std::mem::forget(staging); // moved into place; nothing left to clean
    }
    Ok(dest)
}
