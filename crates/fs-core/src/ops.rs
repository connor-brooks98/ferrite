//! Copy, move, link, rename, duplicate, new folder. Nothing here ever overwrites silently:
//! every name collision asks `on_conflict`, and Replace sends the old item to the Trash.

use crate::error::FsError;
use crate::names::{duplicate_name, unique_name, untitled_folder_name, validate_name};
use crate::trash::trash_item;
use std::ffi::CString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropOp {
    Move,
    Copy,
    Link,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Modifiers {
    pub option: bool,
    pub command: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictChoice {
    KeepBoth,
    Replace,
    Skip,
}

pub type OnConflict<'a> = &'a mut dyn FnMut(&Path) -> ConflictChoice;

/// Cancel and progress hooks for long copies. `progress` receives bytes copied since the last
/// call (only for real copies; APFS clones are instant and report nothing).
#[derive(Default, Clone, Copy)]
pub struct CopyControl<'a> {
    pub cancel: Option<&'a AtomicBool>,
    pub progress: Option<&'a (dyn Fn(u64) + Sync)>,
}

impl CopyControl<'_> {
    fn cancelled(&self) -> bool {
        self.cancel.is_some_and(|c| c.load(Ordering::Relaxed))
    }
}

/// State shared with the copyfile(3) status callback.
struct CbCtx<'a> {
    ctl: &'a CopyControl<'a>,
    last: u64,
}

extern "C" fn copy_status(
    what: libc::c_int,
    stage: libc::c_int,
    state: libc::copyfile_state_t,
    _src: *const libc::c_char,
    _dst: *const libc::c_char,
    ctx: *mut libc::c_void,
) -> libc::c_int {
    // SAFETY: ctx is the CbCtx we registered for this copy.
    let ctx = unsafe { &mut *(ctx as *mut CbCtx) };
    if ctx.ctl.cancelled() {
        return libc::COPYFILE_QUIT;
    }
    if what == libc::COPYFILE_RECURSE_FILE && stage == libc::COPYFILE_START {
        ctx.last = 0; // a new file in a recursive copy
    }
    if what == libc::COPYFILE_COPY_DATA && stage == libc::COPYFILE_PROGRESS {
        let mut copied: libc::off_t = 0;
        // SAFETY: COPYFILE_STATE_COPIED writes an off_t.
        unsafe {
            libc::copyfile_state_get(
                state,
                libc::COPYFILE_STATE_COPIED as u32,
                (&mut copied as *mut libc::off_t).cast(),
            )
        };
        let copied = copied as u64;
        if let Some(p) = ctx.ctl.progress {
            p(copied.saturating_sub(ctx.last));
        }
        ctx.last = copied;
        if ctx.ctl.cancelled() {
            return libc::COPYFILE_QUIT;
        }
    }
    libc::COPYFILE_CONTINUE
}

// Values from <sys/clonefile.h> and <copyfile.h> that the libc crate doesn't export.
const CLONE_NOFOLLOW: u32 = 0x0001;
const COPYFILE_ALL: u32 = 0b1111; // ACL | STAT | XATTR | DATA

/// Decide what a drop of `src` onto `dest_dir` does, like Finder.
pub fn plan_drop(src: &Path, dest_dir: &Path, m: Modifiers) -> Result<DropOp, FsError> {
    check_not_into_itself(src, dest_dir)?;
    Ok(match (m.option, m.command) {
        (true, true) => DropOp::Link,
        (true, false) => DropOp::Copy,
        (false, true) => DropOp::Move,
        (false, false) => {
            if same_volume(src, dest_dir)? {
                DropOp::Move
            } else {
                DropOp::Copy
            }
        }
    })
}

fn check_not_into_itself(src: &Path, dest_dir: &Path) -> Result<(), FsError> {
    let s = fs::canonicalize(src).map_err(|e| FsError::from_io(e, src))?;
    let d = fs::canonicalize(dest_dir).map_err(|e| FsError::from_io(e, dest_dir))?;
    if d.starts_with(&s) {
        return Err(FsError::IntoItself);
    }
    Ok(())
}

fn same_volume(a: &Path, b: &Path) -> Result<bool, FsError> {
    #[cfg(test)]
    if let Some(v) = test_hooks::FORCE_SAME_VOLUME.with(|c| c.get()) {
        return Ok(v);
    }
    let da = fs::symlink_metadata(a)
        .map_err(|e| FsError::from_io(e, a))?
        .dev();
    let db = fs::metadata(b).map_err(|e| FsError::from_io(e, b))?.dev();
    Ok(da == db)
}

fn file_name(src: &Path) -> Result<String, FsError> {
    src.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| FsError::InvalidName(src.display().to_string()))
}

/// Work out the destination path, asking about a collision. `None` means skip.
fn resolve_target(
    src: &Path,
    dest_dir: &Path,
    on_conflict: OnConflict,
) -> Result<Option<PathBuf>, FsError> {
    let name = file_name(src)?;
    let target = dest_dir.join(&name);
    if target.symlink_metadata().is_err() {
        return Ok(Some(target));
    }
    if same_item(&target, src) {
        // (however the path is spelled, e.g. /tmp vs /private/tmp)
        // Dropping an item onto its own folder: Finder makes a copy alongside it.
        return Ok(Some(dest_dir.join(unique_name(dest_dir, &name))));
    }
    match on_conflict(&target) {
        ConflictChoice::Skip => Ok(None),
        ConflictChoice::KeepBoth => Ok(Some(dest_dir.join(unique_name(dest_dir, &name)))),
        ConflictChoice::Replace => {
            trash_item(&target)?;
            Ok(Some(target))
        }
    }
}

fn cstr(p: &Path) -> Result<CString, FsError> {
    CString::new(p.as_os_str().as_bytes())
        .map_err(|_| FsError::InvalidName(p.display().to_string()))
}

/// Clone (APFS, instant) or copy `src` to the new path `dst`, keeping xattrs, tags, dates.
///
/// The data goes to a hidden temporary name in the destination folder first and is renamed into
/// place with `RENAME_EXCL`, so:
/// - a half-finished copy (cancelled, failed, or the app quit) never appears under the real name;
/// - if something else takes `dst` meanwhile, it is left untouched and we report `Conflict`;
/// - copyfile can never merge into, or silently skip, an existing item.
fn raw_copy(src: &Path, dst: &Path, ctl: &CopyControl) -> Result<(), FsError> {
    if ctl.cancelled() {
        return Err(FsError::Cancelled);
    }
    if dst.symlink_metadata().is_ok() {
        return Err(FsError::Conflict(dst.to_path_buf()));
    }
    let parent = dst
        .parent()
        .ok_or_else(|| FsError::InvalidName(dst.display().to_string()))?;
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let tmp = parent.join(format!(
        ".ferrite-partial-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let result = copy_to_new(src, &tmp, ctl);
    if result.is_err() || ctl.cancelled() {
        let _ = remove_any(&tmp); // ours: we just created it
        return result.and(Err(FsError::Cancelled));
    }
    let (t, d) = (cstr(&tmp)?, cstr(dst)?);
    // SAFETY: valid NUL-terminated paths.
    if unsafe { libc::renamex_np(t.as_ptr(), d.as_ptr(), libc::RENAME_EXCL) } != 0 {
        let err = io::Error::last_os_error();
        let _ = remove_any(&tmp);
        return Err(if err.raw_os_error() == Some(libc::EEXIST) {
            FsError::Conflict(dst.to_path_buf())
        } else {
            FsError::from_io(err, dst)
        });
    }
    Ok(())
}

/// Clone or copy `src` to `dst`, which must not exist yet.
fn copy_to_new(src: &Path, dst: &Path, ctl: &CopyControl) -> Result<(), FsError> {
    let (s, d) = (cstr(src)?, cstr(dst)?);
    // SAFETY: valid NUL-terminated paths.
    if !test_hooks::no_clone()
        && unsafe { libc::clonefile(s.as_ptr(), d.as_ptr(), CLONE_NOFOLLOW) } == 0
    {
        return Ok(());
    }
    let flags =
        COPYFILE_ALL | libc::COPYFILE_RECURSIVE | libc::COPYFILE_NOFOLLOW | libc::COPYFILE_EXCL;
    let mut cb_ctx = CbCtx { ctl, last: 0 };
    // SAFETY: state is freed below; the callback and its context outlive the copyfile call.
    let rc = unsafe {
        let state = libc::copyfile_state_alloc();
        // copyfile stores the *value* passed here as the callback (s->statuscb = thing).
        let cb = copy_status as *const libc::c_void;
        libc::copyfile_state_set(state, libc::COPYFILE_STATE_STATUS_CB as u32, cb);
        libc::copyfile_state_set(
            state,
            libc::COPYFILE_STATE_STATUS_CTX as u32,
            (&mut cb_ctx as *mut CbCtx).cast(),
        );
        let rc = libc::copyfile(s.as_ptr(), d.as_ptr(), state, flags);
        libc::copyfile_state_free(state);
        rc
    };
    if ctl.cancelled() {
        return Err(FsError::Cancelled);
    }
    if rc != 0 {
        return Err(FsError::from_io(io::Error::last_os_error(), src));
    }
    // copyfile can return success without creating anything; never report a copy that isn't there.
    if dst.symlink_metadata().is_err() {
        return Err(FsError::Io(io::Error::other("the copy didn't complete")));
    }
    Ok(())
}

fn remove_any(p: &Path) -> io::Result<()> {
    let md = fs::symlink_metadata(p)?;
    if md.is_dir() {
        fs::remove_dir_all(p)
    } else {
        fs::remove_file(p)
    }
}

/// Total bytes of a file or tree (symlinks counted as themselves).
fn tree_size(p: &Path) -> io::Result<u64> {
    let md = fs::symlink_metadata(p)?;
    if !md.is_dir() {
        return Ok(md.len());
    }
    let mut total = 0;
    for e in fs::read_dir(p)? {
        total += tree_size(&e?.path())?;
    }
    Ok(total)
}

/// Same file-system object (device + inode), regardless of how the paths are spelled.
fn same_item(a: &Path, b: &Path) -> bool {
    match (fs::symlink_metadata(a), fs::symlink_metadata(b)) {
        (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
        _ => false,
    }
}

pub fn copy_item(
    src: &Path,
    dest_dir: &Path,
    on_conflict: OnConflict,
) -> Result<Option<PathBuf>, FsError> {
    copy_item_ctl(src, dest_dir, on_conflict, &CopyControl::default())
}

pub fn copy_item_ctl(
    src: &Path,
    dest_dir: &Path,
    on_conflict: OnConflict,
    ctl: &CopyControl,
) -> Result<Option<PathBuf>, FsError> {
    check_not_into_itself(src, dest_dir)?;
    let Some(target) = resolve_target(src, dest_dir, on_conflict)? else {
        return Ok(None);
    };
    raw_copy(src, &target, ctl)?;
    Ok(Some(target))
}

pub fn move_item(
    src: &Path,
    dest_dir: &Path,
    on_conflict: OnConflict,
) -> Result<Option<PathBuf>, FsError> {
    move_item_ctl(src, dest_dir, on_conflict, &CopyControl::default())
}

pub fn move_item_ctl(
    src: &Path,
    dest_dir: &Path,
    on_conflict: OnConflict,
    ctl: &CopyControl,
) -> Result<Option<PathBuf>, FsError> {
    check_not_into_itself(src, dest_dir)?;
    if src
        .parent()
        .is_some_and(|p| p == dest_dir || same_item(p, dest_dir))
    {
        return Ok(Some(src.to_path_buf())); // already there
    }
    let Some(target) = resolve_target(src, dest_dir, on_conflict)? else {
        return Ok(None);
    };
    if same_volume(src, dest_dir)? {
        let (s, d) = (cstr(src)?, cstr(&target)?);
        // RENAME_EXCL: fail rather than overwrite if something appeared in the meantime.
        // SAFETY: valid NUL-terminated paths.
        if unsafe { libc::renamex_np(s.as_ptr(), d.as_ptr(), libc::RENAME_EXCL) } != 0 {
            let err = io::Error::last_os_error();
            return Err(if err.raw_os_error() == Some(libc::EEXIST) {
                FsError::Conflict(target)
            } else {
                FsError::from_io(err, src)
            });
        }
        return Ok(Some(target));
    }
    // Different volume: copy, verify, and only then remove the source.
    raw_copy(src, &target, ctl)?;
    let verified = tree_size(src).ok() == tree_size(&target).ok() && !test_hooks::fail_verify();
    if !verified {
        let _ = remove_any(&target);
        return Err(FsError::Io(io::Error::other(
            "copy could not be verified; the original was kept",
        )));
    }
    remove_any(src).map_err(|e| FsError::from_io(e, src))?;
    Ok(Some(target))
}

/// Make a symlink in `dest_dir` pointing at `src` (absolute path).
pub fn link_item(
    src: &Path,
    dest_dir: &Path,
    on_conflict: OnConflict,
) -> Result<Option<PathBuf>, FsError> {
    // Point at the path as the user sees it (no resolving /var → /private/var).
    let abs = if src.is_absolute() {
        src.to_path_buf()
    } else {
        std::env::current_dir().map_err(FsError::Io)?.join(src)
    };
    let Some(target) = resolve_target(src, dest_dir, on_conflict)? else {
        return Ok(None);
    };
    std::os::unix::fs::symlink(&abs, &target).map_err(|e| FsError::from_io(e, &target))?;
    Ok(Some(target))
}

/// Rename in place. A case-only change of the same item is allowed; any other existing
/// name is a `Conflict`.
pub fn rename_item(p: &Path, new_name: &str) -> Result<PathBuf, FsError> {
    validate_name(new_name)?;
    let parent = p
        .parent()
        .ok_or_else(|| FsError::InvalidName(p.display().to_string()))?;
    let target = parent.join(new_name);
    let src_md = fs::symlink_metadata(p).map_err(|e| FsError::from_io(e, p))?;
    if let Ok(t_md) = fs::symlink_metadata(&target) {
        let same_item = t_md.ino() == src_md.ino() && t_md.dev() == src_md.dev();
        if !same_item {
            return Err(FsError::Conflict(target));
        }
        fs::rename(p, &target).map_err(|e| FsError::from_io(e, p))?;
        return Ok(target);
    }
    let (s, d) = (cstr(p)?, cstr(&target)?);
    // SAFETY: valid NUL-terminated paths.
    if unsafe { libc::renamex_np(s.as_ptr(), d.as_ptr(), libc::RENAME_EXCL) } != 0 {
        let err = io::Error::last_os_error();
        return Err(if err.raw_os_error() == Some(libc::EEXIST) {
            FsError::Conflict(target)
        } else {
            FsError::from_io(err, p)
        });
    }
    Ok(target)
}

pub fn new_folder(dir: &Path) -> Result<PathBuf, FsError> {
    let p = dir.join(untitled_folder_name(dir));
    fs::create_dir(&p).map_err(|e| FsError::from_io(e, dir))?;
    Ok(p)
}

/// Finder's Duplicate (⌘D): "a.txt" → "a copy.txt" in the same folder.
pub fn duplicate(p: &Path) -> Result<PathBuf, FsError> {
    let parent = p
        .parent()
        .ok_or_else(|| FsError::InvalidName(p.display().to_string()))?;
    let target = parent.join(duplicate_name(parent, &file_name(p)?));
    raw_copy(p, &target, &CopyControl::default())?;
    Ok(target)
}

mod test_hooks {
    #[cfg(test)]
    thread_local! {
        pub static FORCE_SAME_VOLUME: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
        pub static FAIL_VERIFY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        pub static FORCE_NO_CLONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    #[cfg(test)]
    pub fn no_clone() -> bool {
        FORCE_NO_CLONE.with(|c| c.get())
    }
    #[cfg(not(test))]
    pub fn no_clone() -> bool {
        false
    }
    #[cfg(test)]
    pub fn fail_verify() -> bool {
        FAIL_VERIFY.with(|c| c.get())
    }
    #[cfg(not(test))]
    pub fn fail_verify() -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn setup() -> (TempDir, PathBuf, PathBuf) {
        let t = TempDir::new().unwrap();
        let (s, d) = (t.path().join("s"), t.path().join("d"));
        fs::create_dir(&s).unwrap();
        fs::create_dir(&d).unwrap();
        (t, s, d)
    }

    fn big_file(dir: &Path, name: &str, mb: usize) -> PathBuf {
        let p = dir.join(name);
        fs::write(&p, vec![7u8; mb * 1024 * 1024]).unwrap();
        p
    }

    #[test]
    fn cancel_before_start_returns_cancelled_no_dest() {
        let (_t, s, d) = setup();
        let f = big_file(&s, "f.bin", 1);
        let cancel = std::sync::atomic::AtomicBool::new(true);
        let ctl = CopyControl {
            cancel: Some(&cancel),
            progress: None,
        };
        let r = copy_item_ctl(&f, &d, &mut |_| ConflictChoice::Skip, &ctl);
        assert!(matches!(r, Err(FsError::Cancelled)), "got {r:?}");
        assert!(!d.join("f.bin").exists());
        assert!(f.exists());
    }

    #[test]
    fn copy_reports_progress_bytes_when_not_cloned() {
        let (_t, s, d) = setup();
        let f = big_file(&s, "f.bin", 3);
        test_hooks::FORCE_NO_CLONE.with(|c| c.set(true));
        let total = std::sync::atomic::AtomicU64::new(0);
        let progress = |n: u64| {
            total.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
        };
        let ctl = CopyControl {
            cancel: None,
            progress: Some(&progress),
        };
        let out = copy_item_ctl(&f, &d, &mut |_| ConflictChoice::Skip, &ctl)
            .unwrap()
            .unwrap();
        test_hooks::FORCE_NO_CLONE.with(|c| c.set(false));
        assert_eq!(fs::metadata(out).unwrap().len(), 3 * 1024 * 1024);
        assert_eq!(
            total.load(std::sync::atomic::Ordering::Relaxed),
            3 * 1024 * 1024
        );
    }

    #[test]
    fn cancel_mid_copy_removes_partial() {
        let (_t, s, d) = setup();
        let f = big_file(&s, "f.bin", 64);
        test_hooks::FORCE_NO_CLONE.with(|c| c.set(true));
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let progress = |_n: u64| cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        let ctl = CopyControl {
            cancel: Some(&cancel),
            progress: Some(&progress),
        };
        let r = copy_item_ctl(&f, &d, &mut |_| ConflictChoice::Skip, &ctl);
        test_hooks::FORCE_NO_CLONE.with(|c| c.set(false));
        assert!(matches!(r, Err(FsError::Cancelled)), "got {r:?}");
        assert!(!d.join("f.bin").exists(), "partial copy left behind");
        assert_eq!(fs::metadata(&f).unwrap().len(), 64 * 1024 * 1024);
    }

    #[test]
    fn copy_failure_does_not_delete_existing_dst() {
        // Something appeared at the destination between the check and the copy: copyfile fails
        // with EEXIST and the newcomer must survive.
        let (_t, s, d) = setup();
        fs::write(s.join("f"), "mine").unwrap();
        fs::write(d.join("f"), "theirs").unwrap();
        test_hooks::FORCE_NO_CLONE.with(|c| c.set(true));
        let r = raw_copy(&s.join("f"), &d.join("f"), &CopyControl::default());
        test_hooks::FORCE_NO_CLONE.with(|c| c.set(false));
        assert!(matches!(r, Err(FsError::Conflict(_))), "got {r:?}");
        assert_eq!(fs::read_to_string(d.join("f")).unwrap(), "theirs");
        let names: Vec<_> = fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(
            names,
            vec![std::ffi::OsString::from("f")],
            "no temporary left behind"
        );
    }

    #[test]
    fn cancelled_copy_never_appears_under_final_name() {
        let (_t, s, d) = setup();
        let f = big_file(&s, "f.bin", 32);
        test_hooks::FORCE_NO_CLONE.with(|c| c.set(true));
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let seen_final = std::sync::atomic::AtomicBool::new(false);
        let dst = d.join("f.bin");
        let progress = |_n: u64| {
            if dst.exists() {
                seen_final.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        };
        let ctl = CopyControl {
            cancel: Some(&cancel),
            progress: Some(&progress),
        };
        let r = copy_item_ctl(&f, &d, &mut |_| ConflictChoice::Skip, &ctl);
        test_hooks::FORCE_NO_CLONE.with(|c| c.set(false));
        assert!(matches!(r, Err(FsError::Cancelled)));
        assert!(
            !seen_final.load(std::sync::atomic::Ordering::Relaxed),
            "partial data visible under the real name"
        );
        assert_eq!(fs::read_dir(&d).unwrap().count(), 0);
    }

    #[test]
    fn cross_volume_move_copies_then_removes_source() {
        let (_t, s, d) = setup();
        fs::create_dir_all(s.join("tree/a")).unwrap();
        fs::write(s.join("tree/a/f"), "data").unwrap();
        test_hooks::FORCE_SAME_VOLUME.with(|c| c.set(Some(false)));
        let out = move_item(&s.join("tree"), &d, &mut |_| ConflictChoice::Skip)
            .unwrap()
            .unwrap();
        test_hooks::FORCE_SAME_VOLUME.with(|c| c.set(None));
        assert_eq!(fs::read_to_string(out.join("a/f")).unwrap(), "data");
        assert!(!s.join("tree").exists());
    }

    #[test]
    fn cross_volume_move_keeps_source_if_copy_short() {
        let (_t, s, d) = setup();
        fs::write(s.join("f"), "data").unwrap();
        test_hooks::FORCE_SAME_VOLUME.with(|c| c.set(Some(false)));
        test_hooks::FAIL_VERIFY.with(|c| c.set(true));
        let r = move_item(&s.join("f"), &d, &mut |_| ConflictChoice::Skip);
        test_hooks::FAIL_VERIFY.with(|c| c.set(false));
        test_hooks::FORCE_SAME_VOLUME.with(|c| c.set(None));
        assert!(r.is_err());
        assert_eq!(fs::read_to_string(s.join("f")).unwrap(), "data");
        assert!(!d.join("f").exists(), "partial copy must be cleaned up");
    }
}
