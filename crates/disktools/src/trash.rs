//! Acting on a tool's list: re-check each item, move it to the Trash, remember it so it can be
//! put back, and (only when asked, after confirmation) empty the Trash.

use crate::checklist::Item;
use fs_core::{FsError, UndoRecord, apply_undo, read_dir_bulk, trash_item, unique_name};
use serde::{Deserialize, Serialize};
use std::os::macos::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// Most items the cleanup history keeps (spec §5.3).
pub const HISTORY_CAP: usize = 500;
const SF_DATALESS: u32 = 0x4000_0000;

/// Where trashed things go.
pub trait Trasher {
    /// Move `p` to the Trash; returns where it now is.
    fn trash(&self, p: &Path) -> Result<PathBuf, FsError>;
}

/// The real Trash, the way Finder does it (so "Put Back" works there too).
pub struct SystemTrash;

impl Trasher for SystemTrash {
    fn trash(&self, p: &Path) -> Result<PathBuf, FsError> {
        trash_item(p)
    }
}

/// A plain folder standing in for the Trash (tests and background runs).
pub struct FolderTrash(pub PathBuf);

impl Trasher for FolderTrash {
    fn trash(&self, p: &Path) -> Result<PathBuf, FsError> {
        let name = p
            .file_name()
            .ok_or_else(|| FsError::NotFound(p.to_path_buf()))?
            .to_string_lossy()
            .into_owned();
        std::fs::create_dir_all(&self.0).map_err(FsError::Io)?;
        let to = self.0.join(unique_name(&self.0, &name));
        std::fs::rename(p, &to).map_err(FsError::Io)?;
        Ok(to)
    }
}

/// Try `primary`; only if it was refused for permissions, try `fallback` (e.g. asking Finder,
/// which can trash items the system call won't move for us).
pub struct FallbackTrash<'a> {
    pub primary: &'a dyn Trasher,
    pub fallback: &'a dyn Trasher,
}

impl Trasher for FallbackTrash<'_> {
    fn trash(&self, p: &Path) -> Result<PathBuf, FsError> {
        match self.primary.trash(p) {
            Err(FsError::PermissionDenied(_)) if !needs_admin(p) => self.fallback.trash(p),
            r => r,
        }
    }
}

/// Asks Finder to move the item to the Trash (Finder's own path: Put Back works, and it can
/// trash items in iCloud folders that NSFileManager's rename is refused for). Uses Apple Events,
/// so macOS asks once for permission to control Finder.
pub struct FinderTrash;

impl Trasher for FinderTrash {
    fn trash(&self, p: &Path) -> Result<PathBuf, FsError> {
        let out = std::process::Command::new("/usr/bin/osascript")
            .args([
                "-e",
                "on run argv",
                "-e",
                "tell application \"Finder\" to set t to delete (POSIX file (item 1 of argv) as alias)",
                "-e",
                "return POSIX path of (t as alias)",
                "-e",
                "end run",
            ])
            .arg(p)
            .output()
            .map_err(FsError::Io)?;
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().trim_end_matches('/').to_string();
            if !s.is_empty() {
                return Ok(PathBuf::from(s));
            }
        }
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        eprintln!("Ferrite: Finder couldn't trash {}: {err}", p.display());
        Err(FsError::PermissionDenied(p.to_path_buf()))
    }
}

/// True if moving `p` needs an administrator: it belongs to root, or its folder isn't writable.
pub fn needs_admin(p: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    // SAFETY: plain query.
    if unsafe { libc::geteuid() } == 0 {
        return false;
    }
    let root_owned = std::fs::symlink_metadata(p).is_ok_and(|m| m.uid() == 0);
    let parent_locked = p.parent().is_some_and(|d| {
        std::ffi::CString::new(d.as_os_str().as_bytes())
            // SAFETY: valid NUL-terminated path.
            .is_ok_and(|c| unsafe { libc::access(c.as_ptr(), libc::W_OK) } != 0)
    });
    root_owned || parent_locked
}

/// The reason shown for an item the Trash refused.
fn refusal_reason(p: &Path, e: &FsError) -> String {
    match e {
        _ if needs_admin(p) => "needs an administrator password".into(),
        FsError::PermissionDenied(_) => "macOS didn't allow moving it".into(),
        FsError::NotFound(_) => "it's no longer there".into(),
        e => e.to_string(),
    }
}

/// Readable lines for skipped items: identical names with the same reason become one line
/// ("909 copies of “x.pdf” in ~/Documents/… — reason"), at most `max` lines.
pub fn summarize_skips(skips: &[(PathBuf, String)], home: &Path, max: usize) -> Vec<String> {
    let mut groups: Vec<((String, String), Vec<&Path>)> = Vec::new();
    for (p, why) in skips {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let parent = p.parent().unwrap_or(Path::new("/"));
        match groups.iter_mut().find(|(k, _)| k.0 == *why && k.1 == name) {
            Some((_, v)) => v.push(parent),
            None => groups.push(((why.clone(), name), vec![parent])),
        }
    }
    let show = |d: &Path| match d.strip_prefix(home) {
        Ok(r) if r.as_os_str().is_empty() => "~".to_string(),
        Ok(r) => format!("~/{}", r.display()),
        Err(_) => d.display().to_string(),
    };
    let mut lines = Vec::new();
    let mut rest = 0;
    for (i, ((why, name), parents)) in groups.iter().enumerate() {
        if i >= max {
            rest += parents.len();
            continue;
        }
        // The deepest folder they all share.
        let mut common = parents[0].to_path_buf();
        for d in &parents[1..] {
            while !d.starts_with(&common) {
                if !common.pop() {
                    break;
                }
            }
        }
        lines.push(if parents.len() > 1 {
            format!("{} copies of “{name}” in {} — {why}", parents.len(), show(&common))
        } else {
            format!("“{name}” in {} — {why}", show(&common))
        });
    }
    if rest > 0 {
        lines.push(format!("…and {rest} more"));
    }
    lines
}

/// An item built from what's on disk now (one folder listing). None if it isn't there.
pub fn item_for_path(p: &Path) -> Option<Item> {
    let parent = p.parent()?;
    let name = p.file_name()?.to_string_lossy().into_owned();
    let e = read_dir_bulk(parent).ok()?.into_iter().find(|e| e.name == name)?;
    Some(Item {
        path: e.path.clone(),
        name: e.name.clone(),
        kind: e.kind,
        flags: e.flags,
        bytes: e.alloc_size,
        size: e.size,
        mtime: index::to_stamp(Some(e.modified)),
        ..Default::default()
    })
}

/// Is the item still what was shown? (There, same size and modified date for files, still a
/// folder for folders, and not turned cloud-only.)
pub fn verify(it: &Item) -> Result<(), String> {
    let m = match std::fs::symlink_metadata(&it.path) {
        Ok(m) => m,
        Err(_) => return Err("it's no longer there".into()),
    };
    if it.flags.is_dir() {
        return if m.is_dir() {
            Ok(())
        } else {
            Err("it changed since the scan".into())
        };
    }
    if m.is_dir() {
        return Err("it changed since the scan".into());
    }
    if m.st_flags() & SF_DATALESS != 0 && !it.flags.is_dataless() {
        return Err("it's in the cloud now".into());
    }
    let stamp = index::to_stamp(m.modified().ok());
    if m.len() != it.size || stamp != it.mtime {
        return Err("it changed since the scan".into());
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Trashed {
    pub original: PathBuf,
    pub in_trash: PathBuf,
    pub bytes: u64,
}

#[derive(Debug, Default)]
pub struct Outcome {
    pub trashed: Vec<Trashed>,
    /// (item, why it was left alone)
    pub skipped: Vec<(PathBuf, String)>,
}

impl Outcome {
    pub fn bytes(&self) -> u64 {
        self.trashed.iter().map(|t| t.bytes).sum()
    }
}

/// Re-check, then trash, each item. Nothing is ever deleted here.
pub fn move_to_trash(items: &[Item], trasher: &dyn Trasher) -> Outcome {
    let mut out = Outcome::default();
    for it in items {
        if let Err(why) = verify(it) {
            out.skipped.push((it.path.clone(), why));
            continue;
        }
        match trasher.trash(&it.path) {
            Ok(in_trash) => out.trashed.push(Trashed {
                original: it.path.clone(),
                in_trash,
                bytes: it.bytes,
            }),
            Err(e) => out.skipped.push((it.path.clone(), refusal_reason(&it.path, &e))),
        }
    }
    out
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Batch {
    label: String,
    when_unix: i64,
    items: Vec<Trashed>,
}

#[derive(Debug, Default)]
pub struct PutBack {
    pub restored: Vec<PathBuf>,
    pub failed: Vec<(PathBuf, String)>,
}

/// The last cleanups (up to 500 items), newest last, so they can be put back.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CleanupHistory {
    batches: Vec<Batch>,
}

impl CleanupHistory {
    /// Missing or unreadable files give an empty history.
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec(self).map_err(std::io::Error::other)?)?;
        std::fs::rename(tmp, path)
    }

    pub fn record(&mut self, label: &str, items: Vec<Trashed>) {
        if items.is_empty() {
            return;
        }
        let when_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        self.batches.push(Batch {
            label: label.into(),
            when_unix,
            items,
        });
        let mut over = self.len().saturating_sub(HISTORY_CAP);
        while over > 0 {
            let first = &mut self.batches[0];
            let n = over.min(first.items.len());
            first.items.drain(..n);
            over -= n;
            if first.items.is_empty() {
                self.batches.remove(0);
            }
        }
    }

    pub fn len(&self) -> usize {
        self.batches.iter().map(|b| b.items.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn last_label(&self) -> Option<&str> {
        self.batches.last().map(|b| b.label.as_str())
    }

    pub fn last_len(&self) -> usize {
        self.batches.last().map_or(0, |b| b.items.len())
    }

    /// Put the most recent cleanup back where it came from ("name 2" if the name is taken).
    pub fn put_back_last(&mut self) -> PutBack {
        let mut out = PutBack::default();
        let Some(b) = self.batches.pop() else {
            return out;
        };
        for t in b.items.into_iter().rev() {
            let r = UndoRecord::Trashed {
                original: t.original.clone(),
                in_trash: t.in_trash.clone(),
            };
            match apply_undo(&r) {
                Ok(()) => out.restored.push(t.original),
                Err(e) => out.failed.push((t.original, e.to_string())),
            }
        }
        out
    }

    /// Where an item now at `in_trash` came from, if a Ferrite cleanup put it there.
    pub fn original_of(&self, in_trash: &Path) -> Option<PathBuf> {
        self.batches
            .iter()
            .rev()
            .flat_map(|b| b.items.iter())
            .find(|t| t.in_trash == in_trash)
            .map(|t| t.original.clone())
    }

    /// Forget one item (it was put back or deleted).
    pub fn forget(&mut self, in_trash: &Path) {
        for b in &mut self.batches {
            b.items.retain(|t| t.in_trash != in_trash);
        }
        self.batches.retain(|b| !b.items.is_empty());
    }

    /// Forget items that were inside `dir` (after it was emptied).
    pub fn forget_under(&mut self, dir: &Path) {
        for b in &mut self.batches {
            b.items.retain(|t| !t.in_trash.starts_with(dir));
        }
        self.batches.retain(|b| !b.items.is_empty());
    }
}

/// The user's Trash folders: `~/.Trash`, iCloud Drive's (items trashed from iCloud folders,
/// e.g. Desktop & Documents, land there and Finder's Trash shows and empties them too), and
/// `.Trashes/<uid>` on every mounted volume. Only real folders count (see `trash_dirs_in`).
pub fn trash_dirs(home: &Path, uid: u32) -> Vec<PathBuf> {
    trash_dirs_in(home, uid, Path::new("/Volumes"))
}

/// `trash_dirs` with the volumes folder given (tests). Every component from the home folder or
/// volume down to a Trash root is checked with lstat (never resolved): it must be a real
/// directory, not a symlink, owned by the user (`.Trashes` may be root's), on the same device
/// as the home folder or volume. A volume carrying `.Trashes/501 -> /Users/me` is skipped
/// instead of having the home folder's contents shown and emptied as Trash.
pub fn trash_dirs_in(home: &Path, uid: u32, volumes: &Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    // The home folder itself may be reached through a link (it is the user's own choice).
    let home_dev = std::fs::metadata(home).ok().map(|m| m.st_dev());
    let trash = home.join(".Trash");
    if home_dev.is_some_and(|d| real_dir(&trash, &[uid], d)) {
        v.push(trash);
    }
    let lib = home.join("Library");
    let docs = lib.join("Mobile Documents");
    let icloud = docs.join(".Trash");
    if home_dev.is_some_and(|d| [&lib, &docs, &icloud].iter().all(|p| real_dir(p, &[uid], d))) {
        v.push(icloud);
    }
    if let Ok(rd) = std::fs::read_dir(volumes) {
        for e in rd.flatten() {
            let vol = e.path();
            let Ok(m) = std::fs::symlink_metadata(&vol) else { continue };
            if !m.is_dir() || m.file_type().is_symlink() {
                continue; // e.g. /Volumes/Macintosh HD -> / (its Trash is ~/.Trash)
            }
            let dev = m.st_dev();
            let trashes = vol.join(".Trashes");
            let mine = trashes.join(uid.to_string());
            if real_dir(&trashes, &[uid, 0], dev) && real_dir(&mine, &[uid], dev) {
                v.push(mine);
            }
        }
    }
    v
}

/// `p` itself (not what it may point to) is a directory owned by one of `owners` on `dev`.
fn real_dir(p: &Path, owners: &[u32], dev: u64) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| {
        m.is_dir() && !m.file_type().is_symlink() && owners.contains(&m.st_uid()) && m.st_dev() == dev
    })
}

/// A Trash root as given to `trash_usage` / `empty_trash`: its last component must be a real
/// directory (lstat), never a symlink. Returns its (device, inode) to re-check later.
fn root_identity(p: &Path) -> Option<(u64, u64)> {
    let m = std::fs::symlink_metadata(p).ok()?;
    (m.is_dir() && !m.file_type().is_symlink()).then(|| (m.st_dev(), m.st_ino()))
}

fn allocated(p: &Path) -> u64 {
    match std::fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => {
            std::fs::read_dir(p)
                .map(|rd| rd.flatten().map(|e| allocated(&e.path())).sum::<u64>())
                .unwrap_or(0)
                + m.st_blocks() * 512
        }
        Ok(m) => m.st_blocks() * 512,
        Err(_) => 0,
    }
}

/// (items, allocated bytes) directly inside the given Trash folders.
pub fn trash_usage(dirs: &[PathBuf]) -> (usize, u64) {
    let mut n = 0;
    let mut bytes = 0;
    for d in dirs {
        if root_identity(d).is_none() {
            continue;
        }
        if let Ok(rd) = std::fs::read_dir(d) {
            for e in rd.flatten() {
                if e.file_name() == ".DS_Store" {
                    continue;
                }
                n += 1;
                bytes += allocated(&e.path());
            }
        }
    }
    (n, bytes)
}

#[derive(Debug, Default)]
pub struct EmptyOutcome {
    pub removed: usize,
    pub freed: u64,
    pub failed: Vec<(PathBuf, String)>,
}

/// Permanently delete everything inside the given folders (never the folders themselves, and
/// nothing outside them). The only permanent delete in Ferrite; callers confirm first.
///
/// Works by file descriptor, so a symlink swapped in after a check can never redirect it: each
/// root is opened with `O_NOFOLLOW | O_DIRECTORY` and must be the very folder lstat saw, owned
/// by this user; everything below is listed with `fdopendir`, inspected with `fstatat(…,
/// AT_SYMLINK_NOFOLLOW)`, descended with `openat(…, O_NOFOLLOW | O_DIRECTORY)` (checked to be
/// the folder just inspected) and removed with `unlinkat`. Links are removed, never followed.
pub fn empty_trash(dirs: &[PathBuf]) -> EmptyOutcome {
    let mut out = EmptyOutcome::default();
    for d in dirs {
        if std::fs::symlink_metadata(d).is_err() {
            continue; // no such Trash (e.g. no iCloud Drive)
        }
        let root = match open_root(d) {
            Ok(fd) => fd,
            Err(e) => {
                out.failed.push((d.clone(), format!("not emptied: {e}")));
                continue;
            }
        };
        let names = match list_at(&root) {
            Ok(n) => n,
            Err(e) => {
                out.failed.push((d.clone(), format!("not emptied: {e}")));
                continue;
            }
        };
        let root_dev = match fstat(&root) {
            Ok(st) => st.st_dev as u64,
            Err(e) => {
                out.failed.push((d.clone(), format!("not emptied: {e}")));
                continue;
            }
        };
        for name in names {
            let counted = name.as_bytes() != b".DS_Store";
            let p = d.join(std::ffi::OsStr::from_bytes(name.as_bytes()));
            // Bytes freed count even when part of an item couldn't be removed.
            let (bytes, err) = remove_entry(&root, root_dev, &name);
            out.freed += bytes;
            match err {
                None if counted => out.removed += 1,
                None => {}
                Some(err) => out.failed.push((p, err)),
            }
        }
    }
    out
}

use std::ffi::{CStr, CString};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;

const DIR_FLAGS: libc::c_int = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

fn last_err() -> std::io::Error {
    std::io::Error::last_os_error()
}

fn fstat(fd: &OwnedFd) -> std::io::Result<libc::stat> {
    // SAFETY: a valid descriptor and a zeroed stat buffer of the right type.
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        if libc::fstat(fd.as_raw_fd(), &mut st) != 0 {
            return Err(last_err());
        }
        Ok(st)
    }
}

fn is_dir(st: &libc::stat) -> bool {
    st.st_mode & libc::S_IFMT == libc::S_IFDIR
}

/// Open a Trash root without following a final symlink, and check through the descriptor
/// that it is a folder owned by this user and the same one lstat sees at that path.
fn open_root(p: &Path) -> std::io::Result<OwnedFd> {
    let refuse = |why: &str| std::io::Error::other(why.to_string());
    let c = CString::new(p.as_os_str().as_bytes()).map_err(|_| refuse("bad path"))?;
    // SAFETY: a valid C string; the returned descriptor is owned below.
    let raw = unsafe { libc::open(c.as_ptr(), DIR_FLAGS) };
    if raw < 0 {
        let e = last_err();
        return Err(if e.raw_os_error() == Some(libc::ELOOP) {
            refuse("a symlink, not a real folder")
        } else {
            e
        });
    }
    // SAFETY: `raw` is a freshly opened descriptor nobody else owns.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let st = fstat(&fd)?;
    // SAFETY: geteuid has no preconditions.
    if !is_dir(&st) || st.st_uid != unsafe { libc::geteuid() } {
        return Err(refuse("not a folder owned by you"));
    }
    match root_identity(p) {
        Some((dev, ino)) if dev == st.st_dev as u64 && ino == st.st_ino => Ok(fd),
        _ => Err(refuse("changed while being opened")),
    }
}

/// The names in the folder `dir` (not "." or ".."), read through a duplicate descriptor. A read
/// error is an error, never mistaken for the end of the listing.
fn list_at(dir: &OwnedFd) -> std::io::Result<Vec<CString>> {
    // SAFETY: dup of a valid descriptor; fdopendir takes ownership of the duplicate and
    // closedir releases it; readdir's entries are copied out before the next call.
    unsafe {
        let dup = libc::dup(dir.as_raw_fd());
        if dup < 0 {
            return Err(last_err());
        }
        let d = libc::fdopendir(dup);
        if d.is_null() {
            let e = last_err();
            libc::close(dup);
            return Err(e);
        }
        libc::rewinddir(d);
        let mut names = Vec::new();
        loop {
            *libc::__error() = 0;
            let ent = libc::readdir(d);
            if ent.is_null() {
                let errno = *libc::__error();
                if errno != 0 {
                    libc::closedir(d);
                    return Err(std::io::Error::from_raw_os_error(errno));
                }
                break;
            }
            let name = CStr::from_ptr((*ent).d_name.as_ptr());
            if name.to_bytes() != b"." && name.to_bytes() != b".." {
                names.push(name.to_owned());
            }
        }
        libc::closedir(d);
        Ok(names)
    }
}

/// What to do with an entry found while emptying, from its device and kind (lstat values).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// A folder on the same volume: empty it, then remove it.
    Descend,
    /// A file, link or other entry: remove the entry itself.
    Unlink,
    /// On another device: a volume mounted inside the Trash (a disk image, a share). Never
    /// entered and never removed, like Finder.
    Mounted,
}

pub(crate) fn step_for(parent_dev: u64, dev: u64, is_dir: bool) -> Step {
    if dev != parent_dev {
        Step::Mounted
    } else if is_dir {
        Step::Descend
    } else {
        Step::Unlink
    }
}

/// Folders nested deeper than this inside one Trash item are left (each level holds a
/// descriptor while it is emptied).
const MAX_DEPTH: usize = 512;

fn fstatat_nofollow(dir: &OwnedFd, name: &CStr) -> std::io::Result<libc::stat> {
    // SAFETY: a valid descriptor, a valid name and a zeroed stat buffer.
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        if libc::fstatat(dir.as_raw_fd(), name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) != 0 {
            return Err(last_err());
        }
        Ok(st)
    }
}

fn unlink_at(dir: &OwnedFd, name: &CStr, flags: libc::c_int) -> std::io::Result<()> {
    // SAFETY: a valid descriptor and name.
    if unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), flags) } != 0 {
        return Err(last_err());
    }
    Ok(())
}

/// Open the folder `name` in `dir` without following links, and check it is the very folder
/// `st` describes.
fn open_child(dir: &OwnedFd, name: &CStr, st: &libc::stat) -> std::io::Result<OwnedFd> {
    // SAFETY: valid descriptor and name; the descriptor is owned below.
    let raw = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), DIR_FLAGS) };
    if raw < 0 {
        return Err(last_err());
    }
    // SAFETY: freshly opened, owned here.
    let child = unsafe { OwnedFd::from_raw_fd(raw) };
    let cst = fstat(&child)?;
    if cst.st_dev != st.st_dev || cst.st_ino != st.st_ino {
        return Err(std::io::Error::other("changed while being emptied"));
    }
    Ok(child)
}

/// A folder being emptied: its descriptor, the names still to remove, its name in its parent,
/// its own allocated bytes, its device, and whether everything inside went.
struct Frame {
    fd: OwnedFd,
    names: Vec<CString>,
    name: CString,
    bytes: u64,
    dev: u64,
    ok: bool,
}

/// Remove the item `name` in the Trash folder `root` (on device `root_dev`) and everything
/// inside it, never following links and never entering another volume. An explicit stack (no
/// recursion); a failure doesn't stop the rest. Returns the bytes freed and the first error.
fn remove_entry(root: &OwnedFd, root_dev: u64, name: &CStr) -> (u64, Option<String>) {
    let mut freed = 0u64;
    let mut first: Option<String> = None;
    let note = |e: String, first: &mut Option<String>| {
        if first.is_none() {
            *first = Some(e);
        }
    };
    let st = match fstatat_nofollow(root, name) {
        Ok(st) => st,
        Err(e) => return (0, Some(e.to_string())),
    };
    match step_for(root_dev, st.st_dev as u64, is_dir(&st)) {
        Step::Mounted => return (0, Some("is a mounted volume".into())),
        Step::Unlink => {
            return match unlink_at(root, name, 0) {
                Ok(()) => (st.st_blocks as u64 * 512, None),
                Err(e) => (0, Some(e.to_string())),
            };
        }
        Step::Descend => {}
    }
    let top = match open_child(root, name, &st).and_then(|fd| list_at(&fd).map(|n| (fd, n))) {
        Ok((fd, names)) => Frame {
            fd,
            names,
            name: name.to_owned(),
            bytes: st.st_blocks as u64 * 512,
            dev: st.st_dev as u64,
            ok: true,
        },
        Err(e) => return (0, Some(e.to_string())),
    };
    let mut stack = vec![top];
    loop {
        let depth = stack.len();
        let Some(frame) = stack.last_mut() else { break };
        if let Some(n) = frame.names.pop() {
            let st = match fstatat_nofollow(&frame.fd, &n) {
                Ok(st) => st,
                Err(e) => {
                    frame.ok = false;
                    note(e.to_string(), &mut first);
                    continue;
                }
            };
            match step_for(frame.dev, st.st_dev as u64, is_dir(&st)) {
                Step::Mounted => {
                    frame.ok = false;
                    note("contains a mounted volume".into(), &mut first);
                }
                Step::Unlink => match unlink_at(&frame.fd, &n, 0) {
                    Ok(()) => freed += st.st_blocks as u64 * 512,
                    Err(e) => {
                        frame.ok = false;
                        note(e.to_string(), &mut first);
                    }
                },
                Step::Descend if depth >= MAX_DEPTH => {
                    frame.ok = false;
                    note("too deeply nested".into(), &mut first);
                }
                Step::Descend => {
                    match open_child(&frame.fd, &n, &st).and_then(|fd| list_at(&fd).map(|l| (fd, l))) {
                        Ok((fd, names)) => stack.push(Frame {
                            fd,
                            names,
                            name: n,
                            bytes: st.st_blocks as u64 * 512,
                            dev: st.st_dev as u64,
                            ok: true,
                        }),
                        Err(e) => {
                            frame.ok = false;
                            note(e.to_string(), &mut first);
                        }
                    }
                }
            }
            continue;
        }
        // This folder is done: remove it from its parent if everything inside went.
        let done = stack.pop().expect("non-empty");
        let Frame { fd, name: done_name, bytes, ok, .. } = done;
        drop(fd);
        let parent = stack.last().map(|f| &f.fd).unwrap_or(root);
        let removed = ok
            && match unlink_at(parent, &done_name, libc::AT_REMOVEDIR) {
                Ok(()) => true,
                Err(e) => {
                    note(e.to_string(), &mut first);
                    false
                }
            };
        if removed {
            freed += bytes;
        } else if let Some(p) = stack.last_mut() {
            p.ok = false;
        }
    }
    (freed, first)
}

/// Where the Trash item at `in_trash` came from: Ferrite's cleanup history first, then the
/// record Finder keeps when it trashed the item. None when neither knows (e.g. items moved
/// there by other apps): don't guess.
pub fn put_back_target(in_trash: &Path, history: &CleanupHistory) -> Option<PathBuf> {
    if let Some(p) = history.original_of(in_trash) {
        return Some(p);
    }
    let dir = in_trash.parent()?;
    let name = in_trash.file_name()?.to_string_lossy().into_owned();
    // Records are relative to the root of the volume the Trash folder is on.
    let volume_root = match dir.strip_prefix("/Volumes") {
        Ok(rest) => Path::new("/Volumes").join(rest.components().next()?),
        Err(_) => PathBuf::from("/"),
    };
    finder_put_back_records(&dir.join(".DS_Store"), &volume_root).remove(&name)
}

/// Move a Trash item back to `original` (its folder is made again if it's gone; "name 2" if
/// the name is taken). Returns where it went.
pub fn put_back_item(in_trash: &Path, original: &Path) -> Result<PathBuf, FsError> {
    let dir = original
        .parent()
        .ok_or_else(|| FsError::NotFound(original.to_path_buf()))?;
    let name = original
        .file_name()
        .ok_or_else(|| FsError::NotFound(original.to_path_buf()))?
        .to_string_lossy()
        .into_owned();
    std::fs::symlink_metadata(in_trash).map_err(|_| FsError::NotFound(in_trash.to_path_buf()))?;
    std::fs::create_dir_all(dir).map_err(FsError::Io)?;
    let to = dir.join(unique_name(dir, &name));
    std::fs::rename(in_trash, &to).map_err(FsError::Io)?;
    Ok(to)
}

/// Where Finder will put items back: the `ptbL` (folder, relative to the volume root) and
/// `ptbN` (name) records Finder writes into a Trash folder's `.DS_Store` when *it* trashes
/// something. Items moved there any other way (NSFileManager, `mv`) have no record. Read-only;
/// returns (name in the Trash → original path below `volume_root`). Unreadable or malformed
/// files give an empty map.
pub fn finder_put_back_records(
    ds_store: &Path,
    volume_root: &Path,
) -> std::collections::HashMap<String, PathBuf> {
    let Ok(data) = std::fs::read(ds_store) else {
        return Default::default();
    };
    let mut folder: std::collections::HashMap<String, String> = Default::default();
    let mut name: std::collections::HashMap<String, String> = Default::default();
    for (file, code, value) in ds_store::records(&data).unwrap_or_default() {
        match code.as_str() {
            "ptbL" => {
                folder.insert(file, value);
            }
            "ptbN" => {
                name.insert(file, value);
            }
            _ => {}
        }
    }
    folder
        .into_iter()
        .filter_map(|(file, dir)| {
            let n = name.get(&file)?;
            let rel = Path::new(dir.trim_start_matches('/')).join(n);
            // Never anything that climbs out of the volume.
            if rel.components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
                return None;
            }
            Some((file, volume_root.join(rel)))
        })
        .collect()
}

/// A minimal reader for Finder's `.DS_Store` (a "buddy allocator" file holding a B-tree of
/// records). Only string (`ustr`) records are returned; everything is bounds-checked.
mod ds_store {
    pub type Record = (String, String, String);

    struct R<'a>(&'a [u8]);

    impl R<'_> {
        fn u32(&self, at: usize) -> Option<u32> {
            let b = self.0.get(at..at.checked_add(4)?)?;
            Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
        }
        fn bytes(&self, at: usize, n: usize) -> Option<&[u8]> {
            self.0.get(at..at.checked_add(n)?)
        }
        fn utf16(&self, at: usize, chars: usize) -> Option<String> {
            let b = self.bytes(at, chars.checked_mul(2)?)?;
            let u: Vec<u16> = b.chunks(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
            Some(String::from_utf16_lossy(&u))
        }
    }

    pub fn records(file: &[u8]) -> Option<Vec<Record>> {
        // The file starts with 4 bytes (1), then the allocator header; offsets are relative to
        // byte 4.
        let d = R(file.get(4..)?);
        if d.bytes(0, 4)? != b"Bud1" {
            return None;
        }
        let root = d.u32(4)? as usize;
        let count = d.u32(root)? as usize;
        if count > 1 << 20 {
            return None;
        }
        let mut offsets = Vec::with_capacity(count);
        for i in 0..count {
            offsets.push(d.u32(root + 8 + 4 * i)?);
        }
        let mut p = root + 8 + 4 * count.div_ceil(256) * 256;
        let toc = d.u32(p)? as usize;
        p += 4;
        let mut dsdb = None;
        for _ in 0..toc.min(1024) {
            let n = *d.0.get(p)? as usize;
            let key = d.bytes(p + 1, n)?;
            let v = d.u32(p + 1 + n)?;
            if key == b"DSDB" {
                dsdb = Some(v as usize);
            }
            p += 1 + n + 4;
        }
        let addr = |i: usize| -> Option<usize> { Some((*offsets.get(i)? & !0x1f) as usize) };
        let top = d.u32(addr(dsdb?)?)? as usize;
        let mut out = Vec::new();
        let mut stack = vec![top];
        let mut visited = 0;
        while let Some(n) = stack.pop() {
            visited += 1;
            if visited > 100_000 {
                return None; // a cycle in a corrupt file
            }
            let mut p = addr(n)?;
            let next = d.u32(p)? as usize;
            let c = d.u32(p + 4)? as usize;
            p += 8;
            for _ in 0..c.min(1 << 16) {
                if next != 0 {
                    stack.push(d.u32(p)? as usize);
                    p += 4;
                }
                let (np, rec) = record(&d, p)?;
                p = np;
                if let Some(r) = rec {
                    out.push(r);
                }
            }
            if next != 0 {
                stack.push(next);
            }
        }
        Some(out)
    }

    fn record(d: &R, mut p: usize) -> Option<(usize, Option<Record>)> {
        let n = d.u32(p)? as usize;
        let name = d.utf16(p + 4, n)?;
        p += 4 + 2 * n;
        let code = String::from_utf8_lossy(d.bytes(p, 4)?).into_owned();
        let ty = d.bytes(p + 4, 4)?;
        p += 8;
        let mut value = None;
        match ty {
            b"bool" => p += 1,
            b"long" | b"shor" | b"type" => p += 4,
            b"comp" | b"dutc" => p += 8,
            b"blob" => p += 4 + d.u32(p)? as usize,
            b"ustr" => {
                let l = d.u32(p)? as usize;
                value = Some(d.utf16(p + 4, l)?);
                p += 4 + 2 * l;
            }
            _ => return None,
        }
        Some((p, value.map(|v| (name, code, v))))
    }
}

#[cfg(test)]
mod walk_tests {
    use super::{Step, step_for};

    #[test]
    fn a_child_on_another_device_is_a_mounted_volume_never_entered_or_removed() {
        assert_eq!(step_for(1, 2, true), Step::Mounted);
        assert_eq!(step_for(1, 2, false), Step::Mounted);
    }

    #[test]
    fn same_device_folders_are_entered_and_everything_else_unlinked() {
        assert_eq!(step_for(7, 7, true), Step::Descend);
        assert_eq!(step_for(7, 7, false), Step::Unlink);
    }
}
