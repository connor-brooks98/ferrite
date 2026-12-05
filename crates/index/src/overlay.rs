//! Live updates on top of a read-only base index. A refreshed folder's fresh listing replaces its
//! base children; a bitset marks base entries that are no longer live (replaced or deleted), so
//! queries skip them with one bit test. Size changes propagate to every ancestor.

use crate::format::{Columns, EntryId, fold, lookup, path_of, to_stamp};
use crate::watch::WatchEvent;
use fs_core::{EntryFlags, FsError, Kind, read_dir_bulk};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// One live entry (from a refreshed folder, or converted from the base).
#[derive(Debug, Clone, PartialEq)]
pub struct OvEntry {
    pub path: PathBuf,
    pub name: String,
    pub folded: String,
    pub flags: EntryFlags,
    pub kind: Kind,
    pub size: u64,
    pub alloc: u64,
    pub mtime: u32,
    pub ctime: u32,
    pub added: u32,
}

impl OvEntry {
    fn from_entry(e: &fs_core::Entry) -> Self {
        OvEntry {
            path: e.path.clone(),
            folded: fold(&e.name),
            name: e.name.clone(),
            flags: e.flags,
            kind: e.kind,
            size: e.size,
            alloc: e.alloc_size,
            mtime: to_stamp(Some(e.modified)),
            ctime: to_stamp(Some(e.created)),
            added: to_stamp(e.added),
        }
    }

    fn from_base(c: &impl Columns, id: EntryId) -> Self {
        OvEntry {
            path: path_of(c, id),
            name: c.name(id).to_string(),
            folded: String::from_utf8_lossy(c.folded(id)).into_owned(),
            flags: c.flags(id),
            kind: c.kind(id),
            size: c.size(id),
            alloc: c.alloc(id),
            mtime: c.mtime(id),
            ctime: c.ctime(id),
            added: c.added(id),
        }
    }

    fn is_descended_dir(&self) -> bool {
        self.flags.is_dir() && !self.flags.contains(EntryFlags::SYMLINK)
    }
}

const WEEK: u64 = 7 * 24 * 3600;

/// Folder names whose contents search hides by default (build output, caches, VCS data).
const DEV_DIRS: [&str; 6] = [
    "node_modules",
    "target",
    ".git",
    "DerivedData",
    "__pycache__",
    ".venv",
];

/// What's remembered about a changed folder in a size-only area: just enough to keep folder
/// sizes right (its files' totals and its subfolders), not its listing.
struct SizeRecord {
    files: (i64, i64),
    subdirs: Vec<PathBuf>,
}

pub struct Index<C: Columns> {
    pub base: C,
    base_created_unix: u64,
    /// Fresh listings of refreshed folders (keyed by folder path).
    dirs: HashMap<PathBuf, Vec<OvEntry>>,
    /// Bit per base id: set = no longer live.
    dead: Vec<u64>,
    /// Bit per base id: set = removed from disk (its subtree's bytes no longer count). A base
    /// entry replaced by a fresh listing of its parent is dead but not gone: its subtree, and so
    /// its rollup, is still valid.
    gone: Vec<u64>,
    /// (logical, allocated) byte deltas per folder path, applied on top of base rollups.
    size_delta: HashMap<PathBuf, (i64, i64)>,
    pending: Vec<PathBuf>,
    /// Areas search hides by default (~/Library, /System…): changes there update folder sizes
    /// only, because their caches churn constantly and full listings would pile up in memory.
    size_only_areas: Vec<PathBuf>,
    size_only: HashMap<PathBuf, SizeRecord>,
    /// Folders the scan skipped (/dev, other volumes…): never scanned when they show up.
    excluded: Vec<PathBuf>,
    limit: usize,
    ov_count: usize,
    /// A full refresh was asked for (never done on the spot; see `decide_refresh`).
    refresh: Option<crate::refresh::RefreshKind>,
}

impl<C: Columns> Index<C> {
    pub fn new(base: C, base_created_unix: u64) -> Self {
        let words = (base.len() as usize).div_ceil(64);
        Index {
            base,
            base_created_unix,
            dirs: HashMap::new(),
            dead: vec![0; words],
            gone: vec![0; words],
            size_delta: HashMap::new(),
            pending: Vec::new(),
            size_only_areas: Vec::new(),
            size_only: HashMap::new(),
            excluded: Vec::new(),
            limit: 200_000,
            ov_count: 0,
            refresh: None,
        }
    }

    pub fn is_live(&self, id: EntryId) -> bool {
        self.dead[id as usize / 64] & (1 << (id % 64)) == 0
    }

    fn kill(&mut self, id: EntryId) {
        self.dead[id as usize / 64] |= 1 << (id % 64);
    }

    fn kill_range(&mut self, r: std::ops::Range<u32>) {
        for id in r {
            self.kill(id);
            self.gone[id as usize / 64] |= 1 << (id % 64);
        }
    }

    fn is_gone(&self, id: EntryId) -> bool {
        self.gone[id as usize / 64] & (1 << (id % 64)) != 0
    }

    /// Everything that's been added or changed since the base was written.
    pub fn overlay_entries(&self) -> impl Iterator<Item = &OvEntry> {
        self.dirs.values().flatten()
    }

    /// Folders in size-only areas (build folders, ~/Library…) that changed since the base was
    /// written. Only their totals are tracked, so their base rows (names, sizes, dates) are
    /// stale: anything that lists their files must read these folders from disk.
    /// Each comes with the bytes its files (not subfolders) hold now, the larger of logical and
    /// allocated: no file in a folder can be bigger than that.
    pub fn size_only_changed(&self) -> impl Iterator<Item = (&Path, u64)> {
        self.size_only
            .iter()
            .map(|(p, r)| (p.as_path(), r.files.0.max(r.files.1).max(0) as u64))
    }

    /// Logical sizes of the folders directly inside `dir`, by name (one pass over its children,
    /// so a listing doesn't pay a path lookup per folder).
    pub fn child_folder_sizes(&self, dir: &Path) -> HashMap<String, u64> {
        let mut out = HashMap::new();
        if self.dirs.contains_key(dir) {
            // Re-read since the base was written: its live entries are in the overlay.
            for e in self.children(dir).into_iter().filter(|e| e.flags.is_dir()) {
                out.insert(e.name.clone(), self.rollup(&e.path).map_or(0, |r| r.0));
            }
            return out;
        }
        let Some(id) = lookup(&self.base, dir) else {
            return out;
        };
        let end = self.base.subtree_end(id);
        let mut c = id + 1;
        while c < end {
            if self.is_live(c) && self.base.flags(c).is_dir() {
                let name = self.base.name(c).to_string();
                let delta = self.size_delta.get(&dir.join(&name)).map_or(0, |d| d.0);
                out.insert(
                    name,
                    (self.base.rollup_size(c) as i64 + delta).max(0) as u64,
                );
            }
            c = self.base.subtree_end(c);
        }
        out
    }

    /// The live children of `dir` (merged view).
    pub fn children(&self, dir: &Path) -> Vec<OvEntry> {
        if let Some(v) = self.dirs.get(dir) {
            return v.clone();
        }
        let Some(id) = lookup(&self.base, dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let end = self.base.subtree_end(id);
        let mut child = id + 1;
        while child < end {
            if self.is_live(child) {
                out.push(OvEntry::from_base(&self.base, child));
            }
            child = self.base.subtree_end(child);
        }
        out
    }

    /// Total logical size under `path` (folders) or of the item itself.
    pub fn rollup_size(&self, path: &Path) -> Option<u64> {
        self.rollup(path).map(|(l, _)| l)
    }

    /// (logical, allocated) totals under `path`.
    pub fn rollup(&self, path: &Path) -> Option<(u64, u64)> {
        let base = lookup(&self.base, path);
        let delta = self.size_delta.get(path).copied();
        if base.is_none() && delta.is_none() {
            return None;
        }
        // A base folder that was removed (and maybe recreated since) contributes nothing; a
        // recreated one's size lives entirely in the deltas.
        let (bl, ba) = base
            .filter(|&id| !self.is_gone(id))
            .map(|id| (self.base.rollup_size(id), self.base.rollup_alloc(id)))
            .unwrap_or((0, 0));
        let (dl, da) = delta.unwrap_or((0, 0));
        Some((
            (bl as i64 + dl).max(0) as u64,
            (ba as i64 + da).max(0) as u64,
        ))
    }

    fn add_delta(&mut self, dir: &Path, dl: i64, da: i64) {
        if dl == 0 && da == 0 {
            return;
        }
        let root = self.base.root().to_path_buf();
        let mut cur = Some(dir);
        while let Some(p) = cur {
            if !p.starts_with(&root) {
                break;
            }
            let e = self.size_delta.entry(p.to_path_buf()).or_insert((0, 0));
            e.0 += dl;
            e.1 += da;
            if p == root {
                break;
            }
            cur = p.parent();
        }
    }

    /// Re-read one folder from disk and merge it in. New subfolders are queued for scanning.
    pub fn refresh_dir(&mut self, dir: &Path) {
        self.refresh(dir, true);
    }

    /// Changes under these folders (and in build/cache folders like node_modules anywhere)
    /// update sizes only. Their file names in search can be stale until the next rebuild.
    pub fn set_size_only_areas(&mut self, areas: Vec<PathBuf>) {
        self.size_only_areas = areas;
    }

    /// The scan's excluded folders (pass `ScanOptions::exclude`).
    pub fn set_excluded(&mut self, excluded: Vec<PathBuf>) {
        self.excluded = excluded;
    }

    fn is_excluded(&self, p: &Path) -> bool {
        self.excluded.iter().any(|e| p.starts_with(e))
    }

    fn is_size_only(&self, dir: &Path) -> bool {
        self.size_only_areas.iter().any(|a| dir.starts_with(a))
            || dir
                .strip_prefix(self.base.root())
                .unwrap_or(dir)
                .components()
                .any(|c| DEV_DIRS.iter().any(|d| c.as_os_str() == *d))
    }

    /// A folder disappeared: drop its subtree; returns the (logical, allocated) bytes it held.
    fn drop_subtree(&mut self, g: &Path) -> (i64, i64) {
        let held = self.rollup(g).map_or((0, 0), |(l, a)| (l as i64, a as i64));
        if let Some(id) = lookup(&self.base, g) {
            let r = self.base.subtree(id);
            self.kill_range(r);
        }
        let removed: usize = self
            .dirs
            .iter()
            .filter(|(k, _)| k.starts_with(g))
            .map(|(_, v)| v.len())
            .sum();
        self.ov_count -= removed;
        self.dirs.retain(|k, _| !k.starts_with(g));
        self.size_delta.retain(|k, _| !k.starts_with(g));
        self.size_only.retain(|k, _| !k.starts_with(g));
        held
    }

    /// Subfolders of `dir` as currently known (for walking a subtree).
    fn subdirs_of(&self, dir: &Path) -> Vec<PathBuf> {
        if let Some(r) = self.size_only.get(dir) {
            return r.subdirs.clone();
        }
        self.children(dir)
            .into_iter()
            .filter(|e| e.is_descended_dir())
            .map(|e| e.path)
            .collect()
    }

    fn refresh_sizes(&mut self, dir: &Path, queue_new: bool) {
        let listing = match read_dir_bulk(dir) {
            Ok(v) => v,
            Err(FsError::NotFound(_)) => return,
            Err(_) => Vec::new(),
        };
        let files = listing
            .iter()
            .filter(|e| !e.flags.is_dir())
            .fold((0i64, 0i64), |(l, a), e| {
                (l + e.size as i64, a + e.alloc_size as i64)
            });
        let subdirs: Vec<PathBuf> = listing
            .iter()
            .filter(|e| e.flags.is_dir() && !e.flags.contains(EntryFlags::SYMLINK))
            .map(|e| e.path.clone())
            .collect();
        let (old_files, old_subdirs) = match self.size_only.get(dir) {
            Some(r) => (r.files, r.subdirs.clone()),
            None => {
                let old = self.children(dir);
                let f = old
                    .iter()
                    .filter(|e| !e.flags.is_dir())
                    .fold((0i64, 0i64), |(l, a), e| {
                        (l + e.size as i64, a + e.alloc as i64)
                    });
                let s = old
                    .iter()
                    .filter(|e| e.is_descended_dir())
                    .map(|e| e.path.clone())
                    .collect();
                (f, s)
            }
        };
        let (mut dl, mut da) = (files.0 - old_files.0, files.1 - old_files.1);
        for g in old_subdirs.iter().filter(|g| !subdirs.contains(g)) {
            let (l, a) = self.drop_subtree(g);
            dl -= l;
            da -= a;
        }
        let added: Vec<PathBuf> = subdirs
            .iter()
            .filter(|s| !old_subdirs.contains(s))
            .cloned()
            .collect();
        self.size_only
            .insert(dir.to_path_buf(), SizeRecord { files, subdirs });
        self.add_delta(dir, dl, da);
        if queue_new {
            let added: Vec<PathBuf> = added.into_iter().filter(|p| !self.is_excluded(p)).collect();
            self.pending.extend(added);
        }
    }

    fn refresh(&mut self, dir: &Path, queue_new: bool) {
        if self.is_excluded(dir) {
            return;
        }
        if self.is_size_only(dir) {
            self.refresh_sizes(dir, queue_new);
            return;
        }
        let listing = match read_dir_bulk(dir) {
            Ok(v) => v,
            Err(FsError::NotFound(_)) => return, // the parent's refresh removes it
            Err(_) => Vec::new(),
        };
        let new: Vec<OvEntry> = listing.iter().map(OvEntry::from_entry).collect();
        let old = self.children(dir);
        let files = |v: &[OvEntry]| -> (i64, i64) {
            v.iter()
                .filter(|e| !e.flags.is_dir())
                .fold((0, 0), |(l, a), e| (l + e.size as i64, a + e.alloc as i64))
        };
        let (nl, na) = files(&new);
        let (ol, oa) = files(&old);
        let mut dl = nl - ol;
        let mut da = na - oa;
        // Folders that disappeared take their whole subtree with them.
        let gone: Vec<PathBuf> = old
            .iter()
            .filter(|o| o.is_descended_dir() && !new.iter().any(|n| n.path == o.path))
            .map(|o| o.path.clone())
            .collect();
        for g in gone {
            let (l, a) = self.drop_subtree(&g);
            dl -= l;
            da -= a;
        }
        let added: Vec<PathBuf> = new
            .iter()
            .filter(|n| n.is_descended_dir() && !old.iter().any(|o| o.path == n.path))
            .map(|n| n.path.clone())
            .collect();
        // The base's direct children of this folder are replaced by the fresh listing.
        if !self.dirs.contains_key(dir)
            && let Some(id) = lookup(&self.base, dir)
        {
            let end = self.base.subtree_end(id);
            let mut child = id + 1;
            while child < end {
                let next = self.base.subtree_end(child);
                self.kill(child);
                child = next;
            }
        }
        self.ov_count -= self.dirs.get(dir).map_or(0, Vec::len);
        self.ov_count += new.len();
        self.dirs.insert(dir.to_path_buf(), new);
        self.add_delta(dir, dl, da);
        if queue_new {
            let added: Vec<PathBuf> = added.into_iter().filter(|p| !self.is_excluded(p)).collect();
            self.pending.extend(added);
        }
    }

    /// New folders found by `refresh_dir` that still need their contents read.
    pub fn take_pending_scan(&mut self) -> Vec<PathBuf> {
        std::mem::take(&mut self.pending)
    }

    /// Re-read `dir` and everything below it.
    pub fn rescan_subtree(&mut self, dir: &Path) {
        if self.is_excluded(dir) {
            return;
        }
        self.refresh(dir, false);
        for s in self.subdirs_of(dir) {
            self.rescan_subtree(&s);
        }
    }

    /// Apply one watcher event.
    pub fn apply(&mut self, ev: WatchEvent) {
        match ev {
            WatchEvent::DirChanged(p) => {
                self.refresh_dir(&p);
                for n in self.take_pending_scan() {
                    self.rescan_subtree(&n);
                }
            }
            WatchEvent::MustRescan(p) => self.rescan_subtree(&p),
            WatchEvent::EventsDropped => self.want_refresh(crate::refresh::RefreshKind::Deferred),
            WatchEvent::HistoryLost | WatchEvent::RootChanged => {
                self.want_refresh(crate::refresh::RefreshKind::HistoryLost)
            }
            WatchEvent::HistoryDone => {}
        }
    }

    /// The folders holding the most overlay entries (diagnostics).
    pub fn overlay_top_dirs(&self, n: usize) -> Vec<(PathBuf, usize)> {
        let mut v: Vec<(PathBuf, usize)> = self
            .dirs
            .iter()
            .map(|(k, e)| (k.clone(), e.len()))
            .collect();
        v.sort_by_key(|e| std::cmp::Reverse(e.1));
        v.truncate(n);
        v
    }

    /// Entries held in the overlay (changes since the base was written).
    pub fn overlay_len(&self) -> usize {
        self.ov_count
    }

    fn want_refresh(&mut self, k: crate::refresh::RefreshKind) {
        self.refresh = Some(self.refresh.map_or(k, |old| old.max(k)));
    }

    /// Whether (and why) the volume should be rebuilt in the background.
    pub fn refresh_wanted(&self) -> Option<crate::refresh::RefreshKind> {
        self.refresh
    }

    pub fn set_compaction_limit(&mut self, n: usize) {
        self.limit = n;
    }

    /// Time to write a fresh base: the overlay is large, or the base is over a week old.
    pub fn needs_compaction(&self, now_unix: u64) -> bool {
        self.ov_count > self.limit || now_unix.saturating_sub(self.base_created_unix) > WEEK
    }
}
