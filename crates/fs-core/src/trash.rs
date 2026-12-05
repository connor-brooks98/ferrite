use crate::error::FsError;
use objc2_foundation::{NSFileManager, NSString, NSURL};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static STAND_IN: OnceLock<PathBuf> = OnceLock::new();

/// Tests only: from now on, "trashing" moves items into `dir` instead of the real Trash, so
/// test runs never fill the owner's Trash or leave Put Back records behind. The first call
/// wins for the whole process.
#[doc(hidden)]
pub fn use_stand_in_trash(dir: &Path) {
    let _ = STAND_IN.set(dir.to_path_buf());
}

fn stand_in_trash(p: &Path, dir: &Path) -> Result<PathBuf, (FsError, String)> {
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned());
    let name = name.ok_or_else(|| (FsError::NotFound(p.to_path_buf()), "no name".into()))?;
    let to = dir.join(crate::names::unique_name(dir, &name));
    std::fs::rename(p, &to).map_err(|e| (FsError::from_io(e, p), "stand-in trash".into()))?;
    Ok(to)
}

/// Move `p` to the Trash the way Finder does, so "Put Back" works.
/// Returns where the item now lives inside the Trash.
pub fn trash_item(p: &Path) -> Result<PathBuf, FsError> {
    trash_item_detailed(p).map_err(|(e, _)| e)
}

/// Like `trash_item`, also giving the full NSError (domain, code, user info and underlying
/// errors) when it fails; failures are logged to stderr too.
pub fn trash_item_detailed(p: &Path) -> Result<PathBuf, (FsError, String)> {
    if p.symlink_metadata().is_err() {
        return Err((FsError::NotFound(p.to_path_buf()), "not found".into()));
    }
    #[cfg(test)]
    let _ = STAND_IN
        .set(std::env::temp_dir().join(format!("ferrite-unit-trash-{}", std::process::id())));
    if let Some(dir) = STAND_IN.get() {
        let _ = std::fs::create_dir_all(dir);
        return stand_in_trash(p, dir);
    }
    let url = NSURL::fileURLWithPath(&NSString::from_str(&p.to_string_lossy()));
    let fm = NSFileManager::defaultManager();
    let mut out = None;
    if let Err(e) = fm.trashItemAtURL_resultingItemURL_error(&url, Some(&mut out)) {
        let code = e.code();
        let detail = format!(
            "domain {} code {code}: {} | {:?}",
            e.domain(),
            e.localizedDescription(),
            e.userInfo()
        );
        eprintln!("Ferrite: trash {}: {detail}", p.display());
        if let Some(log) = std::env::var_os("FERRITE_TRASH_LOG") {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(log)
            {
                let _ = writeln!(f, "{}\t{detail}", p.display());
            }
        }
        // NSFileWriteNoPermissionError (513) / NSFileReadNoPermissionError (257)
        let err = if code == 513 || code == 257 {
            FsError::PermissionDenied(p.to_path_buf())
        } else {
            FsError::Io(std::io::Error::other(e.localizedDescription().to_string()))
        };
        return Err((err, detail));
    }
    out.and_then(|u| u.path())
        .map(|s| PathBuf::from(s.to_string()))
        .ok_or_else(|| {
            (
                FsError::Io(std::io::Error::other("Trash did not report a location")),
                "no resulting URL".into(),
            )
        })
}
