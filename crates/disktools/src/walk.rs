//! One pass over the index (base columns plus the live overlay) yielding files and packages.
//! Folders aren't items; packages (apps, photo libraries…) are, sized by their rollups, and
//! their insides are skipped. Excluded subtrees are skipped by jumping to `subtree_end`.

use fs_core::{EntryFlags, Kind};
use index::{Columns, EntryId, Index, lookup, path_of};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// A file or package found in the index.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub path: PathBuf,
    pub name: String,
    pub kind: Kind,
    pub flags: EntryFlags,
    /// Logical bytes (packages: total of their contents).
    pub size: u64,
    /// Bytes allocated on this disk (0 for cloud-only files).
    pub alloc: u64,
    /// Stamps as stored in the index (seconds since 2001, 0 = unknown).
    pub mtime: u32,
    pub ctime: u32,
    pub added: u32,
}

impl Found {
    /// The most recent of modified and added, as Unix seconds (None if both unknown).
    pub fn touched_unix(&self) -> Option<i64> {
        index::stamp_to_unix(self.mtime.max(self.added))
    }
}

/// The cheap fields a walk filters on before it builds a path.
pub struct Lite<'a> {
    pub name: &'a str,
    pub kind: Kind,
    pub flags: EntryFlags,
    pub size: u64,
    pub alloc: u64,
    pub mtime: u32,
    pub added: u32,
}

#[derive(Debug, Clone, Default)]
pub struct WalkOptions {
    /// Only under this folder (None = the whole index).
    pub scope: Option<PathBuf>,
    /// Subtrees left out (unless the scope itself is inside one).
    pub excluded: Vec<PathBuf>,
    /// Include dotfiles and `UF_HIDDEN` items (and the insides of hidden folders).
    pub include_hidden: bool,
    /// The smallest file `pre` can accept (0 = any). Changed build/cache folders whose files
    /// add up to less are not read from disk at all.
    pub min_file_bytes: u64,
}

/// What disk tools leave out by default: the system, swap and the Trash. `~/Library` and
/// `/Library` stay in; that's where caches and simulators fill disks.
pub fn default_excluded(home: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = ["/System", "/usr", "/private", "/bin", "/sbin", "/dev", "/.Trashes"]
        .iter()
        .map(PathBuf::from)
        .collect();
    v.push(home.join(".Trash"));
    v
}

/// Call `f` for every live file and package that `pre` accepts.
pub fn walk_files<C: Columns>(
    idx: &Index<C>,
    o: &WalkOptions,
    cancel: &AtomicBool,
    pre: impl Fn(&Lite) -> bool,
    f: impl FnMut(Found),
) {
    walk_files_ticking(idx, o, cancel, pre, f, &mut |_| {});
}

/// Like `walk_files`, calling `tick(entries visited)` every few thousand entries and at the end
/// (for progress reports while the walk runs).
pub fn walk_files_ticking<C: Columns>(
    idx: &Index<C>,
    o: &WalkOptions,
    cancel: &AtomicBool,
    pre: impl Fn(&Lite) -> bool,
    mut f: impl FnMut(Found),
    tick: &mut dyn FnMut(u64),
) {
    let base = &idx.base;
    let excluded: Vec<&PathBuf> = o
        .excluded
        .iter()
        .filter(|ex| o.scope.as_ref().is_none_or(|s| !s.starts_with(ex)))
        .collect();
    let excluded_ids: HashSet<EntryId> =
        excluded.iter().filter_map(|p| lookup(base, p)).collect();
    let (lo, hi) = match &o.scope {
        None => (1, base.len()),
        Some(s) => match lookup(base, s) {
            Some(id) => (id + 1, base.subtree_end(id)),
            None => (0, 0),
        },
    };
    // Changed folders in size-only areas: their base rows are stale, so they're read from disk.
    let stale = stale_dirs(idx, o, &excluded);
    // Every changed folder's base rows are skipped; only folders whose files could pass `pre`
    // (by total size) are read from disk.
    let stale_ids: HashSet<EntryId> = stale.iter().filter_map(|(p, _)| lookup(base, p)).collect();
    let stale: Vec<PathBuf> = stale
        .into_iter()
        .filter(|&(_, bytes)| bytes >= o.min_file_bytes.max(1))
        .map(|(p, _)| p)
        .collect();
    let mut id = lo;
    let mut checks = 0u32;
    while id < hi {
        checks += 1;
        if checks.is_multiple_of(4096) {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            tick(checks as u64);
        }
        let flags = base.flags(id);
        let hidden = !o.include_hidden && flags.is_hidden();
        if flags.is_dir() && (hidden || excluded_ids.contains(&id)) {
            id = base.subtree_end(id);
            continue;
        }
        let live = idx.is_live(id);
        if flags.contains(EntryFlags::SYMLINK) || hidden {
            id += 1;
            continue;
        }
        if flags.is_dir() && !flags.is_package() {
            id += 1; // descend (a replaced folder's contents are still live)
            continue;
        }
        let pkg = flags.is_package();
        if !stale_ids.is_empty() && base.parent(id).is_some_and(|p| stale_ids.contains(&p)) {
            id = if pkg { base.subtree_end(id) } else { id + 1 };
            continue;
        }
        let (size, alloc) = if pkg {
            (base.rollup_size(id), base.rollup_alloc(id))
        } else {
            (base.size(id), base.alloc(id))
        };
        let lite = Lite {
            name: base.name(id),
            kind: base.kind(id),
            flags,
            size,
            alloc,
            mtime: base.mtime(id),
            added: base.added(id),
        };
        if live && pre(&lite) {
            let path = path_of(base, id);
            let (size, alloc) = if pkg {
                idx.rollup(&path).unwrap_or((size, alloc))
            } else {
                (size, alloc)
            };
            f(Found {
                name: lite.name.to_string(),
                kind: lite.kind,
                flags,
                size,
                alloc,
                mtime: lite.mtime,
                ctime: base.ctime(id),
                added: lite.added,
                path,
            });
        }
        id = if pkg { base.subtree_end(id) } else { id + 1 };
    }
    walk_overlay(idx, o, &excluded, &pre, &mut f);
    walk_stale(idx, &stale, o.include_hidden, &pre, &mut f);
    tick(checks as u64);
}

/// Changed size-only folders inside the walk's scope that it would otherwise visit.
/// Each with the bytes its files hold now.
fn stale_dirs<C: Columns>(
    idx: &Index<C>,
    o: &WalkOptions,
    excluded: &[&PathBuf],
) -> Vec<(PathBuf, u64)> {
    let root = idx.base.root().to_path_buf();
    let ov_packages = HashSet::new();
    let mut pkg_memo: HashMap<PathBuf, bool> = HashMap::new();
    let mut hidden_memo: HashMap<PathBuf, bool> = HashMap::new();
    let mut out: Vec<(PathBuf, u64)> = idx
        .size_only_changed()
        .filter(|(d, _)| o.scope.as_ref().is_none_or(|s| d.starts_with(s)))
        .filter(|(d, _)| !excluded.iter().any(|ex| d.starts_with(ex)))
        .map(|(d, bytes)| (d.to_path_buf(), bytes))
        .collect();
    out.retain(|(d, _)| {
        !(!o.include_hidden && hidden_below(idx, d, &root, &mut hidden_memo))
            && !inside_package(idx, &ov_packages, d, &root, &mut pkg_memo)
    });
    out.sort();
    out
}

/// Is `dir`, or a folder it's in (below the index root), hidden?
fn hidden_below<C: Columns>(
    idx: &Index<C>,
    dir: &Path,
    root: &Path,
    memo: &mut HashMap<PathBuf, bool>,
) -> bool {
    if dir == root || !dir.starts_with(root) {
        return false;
    }
    if let Some(&v) = memo.get(dir) {
        return v;
    }
    let v = dir
        .file_name()
        .is_some_and(|n| n.to_string_lossy().starts_with('.'))
        || lookup(&idx.base, dir).is_some_and(|id| idx.base.flags(id).is_hidden())
        || dir
            .parent()
            .is_some_and(|p| hidden_below(idx, p, root, memo));
    memo.insert(dir.to_path_buf(), v);
    v
}

/// The files and packages directly inside each stale folder, as they are on disk now.
fn walk_stale<C: Columns>(
    idx: &Index<C>,
    stale: &[PathBuf],
    include_hidden: bool,
    pre: &impl Fn(&Lite) -> bool,
    f: &mut impl FnMut(Found),
) {
    use rayon::prelude::*;
    // Listing folders is system-call bound: read a batch in parallel, then filter in order.
    for batch in stale.chunks(256) {
        let listings: Vec<Vec<fs_core::Entry>> = batch
            .par_iter()
            .map(|d| fs_core::read_dir_bulk(d).unwrap_or_default()) // gone: its parent drops it
            .collect();
        for e in listings.into_iter().flatten() {
            if e.flags.contains(EntryFlags::SYMLINK)
                || (e.flags.is_dir() && !e.flags.is_package())
                || (!include_hidden && e.flags.is_hidden())
            {
                continue;
            }
            let (size, alloc) = if e.flags.is_package() {
                idx.rollup(&e.path).unwrap_or((e.size, e.alloc_size))
            } else {
                (e.size, e.alloc_size)
            };
            let mtime = index::to_stamp(Some(e.modified));
            let added = index::to_stamp(e.added);
            let lite = Lite {
                name: &e.name,
                kind: e.kind,
                flags: e.flags,
                size,
                alloc,
                mtime,
                added,
            };
            if pre(&lite) {
                f(Found {
                    name: e.name.clone(),
                    kind: e.kind,
                    flags: e.flags,
                    size,
                    alloc,
                    mtime,
                    ctime: index::to_stamp(Some(e.created)),
                    added,
                    path: e.path,
                });
            }
        }
    }
}

fn walk_overlay<C: Columns>(
    idx: &Index<C>,
    o: &WalkOptions,
    excluded: &[&PathBuf],
    pre: &impl Fn(&Lite) -> bool,
    f: &mut impl FnMut(Found),
) {
    let base = &idx.base;
    let root = base.root().to_path_buf();
    let ov_packages: HashSet<&Path> = idx
        .overlay_entries()
        .filter(|e| e.flags.is_package())
        .map(|e| e.path.as_path())
        .collect();
    let mut memo: HashMap<PathBuf, bool> = HashMap::new();
    for e in idx.overlay_entries() {
        if let Some(s) = &o.scope
            && (!e.path.starts_with(s) || &e.path == s)
        {
            continue;
        }
        if excluded.iter().any(|ex| e.path.starts_with(ex))
            || e.flags.contains(EntryFlags::SYMLINK)
            || (e.flags.is_dir() && !e.flags.is_package())
        {
            continue;
        }
        let rel = e.path.strip_prefix(&root).unwrap_or(&e.path);
        if !o.include_hidden
            && (e.flags.is_hidden()
                || rel
                    .components()
                    .any(|c| c.as_os_str().to_string_lossy().starts_with('.')))
        {
            continue;
        }
        if let Some(dir) = e.path.parent()
            && inside_package(idx, &ov_packages, dir, &root, &mut memo)
        {
            continue;
        }
        let (size, alloc) = if e.flags.is_package() {
            idx.rollup(&e.path).unwrap_or((0, 0))
        } else {
            (e.size, e.alloc)
        };
        let lite = Lite {
            name: &e.name,
            kind: e.kind,
            flags: e.flags,
            size,
            alloc,
            mtime: e.mtime,
            added: e.added,
        };
        if pre(&lite) {
            f(Found {
                path: e.path.clone(),
                name: e.name.clone(),
                kind: e.kind,
                flags: e.flags,
                size,
                alloc,
                mtime: e.mtime,
                ctime: e.ctime,
                added: e.added,
            });
        }
    }
}

/// Is `dir` a package, or inside one (below the index root)?
fn inside_package<C: Columns>(
    idx: &Index<C>,
    ov_packages: &HashSet<&Path>,
    dir: &Path,
    root: &Path,
    memo: &mut HashMap<PathBuf, bool>,
) -> bool {
    if dir == root || !dir.starts_with(root) {
        return false;
    }
    if let Some(&v) = memo.get(dir) {
        return v;
    }
    let v = ov_packages.contains(dir)
        || lookup(&idx.base, dir).is_some_and(|id| idx.base.flags(id).is_package())
        || dir
            .parent()
            .is_some_and(|p| inside_package(idx, ov_packages, p, root, memo));
    memo.insert(dir.to_path_buf(), v);
    v
}

/// The item at `path` in the base index (folders and packages sized by their rollups).
pub fn found_at<C: Columns>(idx: &Index<C>, path: &Path) -> Option<Found> {
    let base = &idx.base;
    let id = lookup(base, path)?;
    let flags = base.flags(id);
    let (size, alloc) = if flags.is_dir() {
        idx.rollup(path)?
    } else {
        (base.size(id), base.alloc(id))
    };
    Some(Found {
        path: path.to_path_buf(),
        name: base.name(id).to_string(),
        kind: base.kind(id),
        flags,
        size,
        alloc,
        mtime: base.mtime(id),
        ctime: base.ctime(id),
        added: base.added(id),
    })
}

/// Bring a found item up to date with the disk just before it's shown: a file's size,
/// allocated bytes and modified date are read again (the index can lag a change, and the
/// Trash's re-check compares against what was shown). False if it's gone, or a file became a
/// folder or the other way round. Packages and folders keep their index rollups.
pub fn restat(f: &mut Found) -> bool {
    use std::os::macos::fs::MetadataExt;
    let Ok(m) = std::fs::symlink_metadata(&f.path) else {
        return false;
    };
    if f.flags.is_dir() {
        return m.is_dir();
    }
    if m.is_dir() {
        return false;
    }
    f.size = m.len();
    f.mtime = index::to_stamp(m.modified().ok());
    if !f.flags.is_dataless() {
        f.alloc = m.st_blocks() * 512;
    }
    true
}
