//! ⌘Z for file operations. Undo never deletes: undoing a copy or a new folder sends it to the
//! Trash, and restoring onto a name that's now taken picks "name 2".

use crate::error::FsError;
use crate::names::unique_name;
use crate::ops::{ConflictChoice, move_item};
use crate::trash::trash_item;
use std::collections::VecDeque;
use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

pub const UNDO_CAP: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoRecord {
    Moved {
        from: PathBuf,
        to: PathBuf,
    },
    Copied {
        created: PathBuf,
    },
    Renamed {
        from: PathBuf,
        to: PathBuf,
    },
    Created {
        path: PathBuf,
    },
    Trashed {
        original: PathBuf,
        in_trash: PathBuf,
    },
    Batch(Vec<UndoRecord>),
}

#[derive(Debug, Default)]
pub struct UndoLog {
    records: VecDeque<UndoRecord>,
}

impl UndoLog {
    pub fn push(&mut self, r: UndoRecord) {
        if let UndoRecord::Batch(v) = &r
            && v.is_empty()
        {
            return;
        }
        if self.records.len() == UNDO_CAP {
            self.records.pop_front();
        }
        self.records.push_back(r);
    }

    /// Undo the most recent record. `Ok(None)` when there is nothing to undo.
    /// Everything that can be put back is; anything that can't (e.g. deleted elsewhere since) is
    /// reported in the error. The record is consumed either way, so one stale item never blocks
    /// the rest of the history.
    pub fn undo(&mut self) -> Result<Option<UndoRecord>, FsError> {
        let Some(r) = self.records.pop_back() else {
            return Ok(None);
        };
        apply_undo(&r).map(|()| Some(r))
    }

    /// Take the most recent record without applying it (apply it with `apply_undo`, e.g. off
    /// the main thread).
    pub fn pop(&mut self) -> Option<UndoRecord> {
        self.records.pop_back()
    }

    pub fn peek(&self) -> Option<&UndoRecord> {
        self.records.back()
    }
    pub fn len(&self) -> usize {
        self.records.len()
    }
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }
    /// Drop records that refer to anything under `prefix` (e.g. after Empty Trash).
    pub fn forget_under(&mut self, prefix: &Path) {
        self.records.retain(|r| !mentions(r, prefix));
    }
}

fn mentions(r: &UndoRecord, prefix: &Path) -> bool {
    match r {
        UndoRecord::Moved { from, to } | UndoRecord::Renamed { from, to } => {
            from.starts_with(prefix) || to.starts_with(prefix)
        }
        UndoRecord::Copied { created: p } | UndoRecord::Created { path: p } => {
            p.starts_with(prefix)
        }
        UndoRecord::Trashed { original, in_trash } => {
            original.starts_with(prefix) || in_trash.starts_with(prefix)
        }
        UndoRecord::Batch(v) => v.iter().any(|r| mentions(r, prefix)),
    }
}

/// Reverse one record on disk.
pub fn apply_undo(r: &UndoRecord) -> Result<(), FsError> {
    match r {
        UndoRecord::Moved { from, to } | UndoRecord::Renamed { from, to } => restore(to, from),
        UndoRecord::Trashed { original, in_trash } => restore(in_trash, original),
        UndoRecord::Copied { created: p } | UndoRecord::Created { path: p } => {
            trash_item(p).map(|_| ())
        }
        UndoRecord::Batch(v) => {
            // Undo every part (newest first); collect failures instead of stopping at the first.
            let failures: Vec<String> = v
                .iter()
                .rev()
                .filter_map(|r| apply_undo(r).err())
                .map(|e| e.to_string())
                .collect();
            if failures.is_empty() {
                Ok(())
            } else {
                Err(FsError::Io(std::io::Error::other(format!(
                    "{} item(s) couldn't be put back: {}",
                    failures.len(),
                    failures.join("; ")
                ))))
            }
        }
    }
}

/// Put `current` back at `original` (or "original 2" if that name is taken now).
fn restore(current: &Path, original: &Path) -> Result<(), FsError> {
    let parent = original
        .parent()
        .ok_or_else(|| FsError::NotFound(original.to_path_buf()))?;
    let name = original
        .file_name()
        .ok_or_else(|| FsError::NotFound(original.to_path_buf()))?;
    let target = parent.join(unique_name(parent, &name.to_string_lossy()));
    let c = CString::new(current.as_os_str().as_bytes())
        .map_err(|_| FsError::NotFound(current.to_path_buf()))?;
    let t = CString::new(target.as_os_str().as_bytes())
        .map_err(|_| FsError::NotFound(target.clone()))?;
    // SAFETY: valid NUL-terminated paths.
    if unsafe { libc::renamex_np(c.as_ptr(), t.as_ptr(), libc::RENAME_EXCL) } == 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    if err.raw_os_error() != Some(libc::EXDEV) {
        return Err(FsError::from_io(err, current));
    }
    // Across volumes: move into the folder, then give it back its name.
    let moved = move_item(current, parent, &mut |_| ConflictChoice::KeepBoth)?
        .ok_or_else(|| FsError::Conflict(target.clone()))?;
    if moved != target {
        let tn = target.file_name().unwrap().to_string_lossy().into_owned();
        crate::ops::rename_item(&moved, &tn)?;
    }
    Ok(())
}
