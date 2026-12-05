//! Whole-volume scan. Phase 1 reads directories in parallel (rayon) into a compact tree of
//! records (names and numbers only, no full paths). Phase 2 walks that tree once in depth-first
//! preorder into an `IndexBuilder`, freeing nodes as it goes.

use crate::format::{IndexBuilder, IndexData, Record};
use fs_core::{EntryFlags, FsError, read_dir_bulk};
use rayon::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct ScanOptions {
    pub root: PathBuf,
    /// Paths that are not indexed at all (and not descended into).
    pub exclude: Vec<PathBuf>,
    /// Don't descend into directories on a different device than the root.
    pub one_volume: bool,
}

impl ScanOptions {
    /// Settings for indexing a volume. The boot volume "/" is scanned across its firmlinks
    /// (/Users, /Applications … live on the Data volume) with other mounts excluded, so nothing
    /// is counted twice; any other volume stays on its own device.
    pub fn for_volume(root: &Path) -> Self {
        if root == Path::new("/") {
            let exclude = [
                "/System/Volumes",
                "/Volumes",
                "/dev",
                "/private/var/vm",
                // Temp and per-user cache folders churn all day and search hides /private
                // anyway; indexing them would only grow the overlay and force rebuilds.
                "/private/var/folders",
                "/private/tmp",
                "/.Spotlight-V100",
                "/.MobileBackups",
                "/.fseventsd",
                "/Network",
                "/net",
                "/home",
                "/cores",
            ]
            .into_iter()
            .map(PathBuf::from)
            .collect();
            ScanOptions {
                root: root.to_path_buf(),
                exclude,
                one_volume: false,
            }
        } else {
            let exclude = [
                ".Spotlight-V100",
                ".fseventsd",
                ".Trashes",
                ".MobileBackups",
            ]
            .iter()
            .map(|n| root.join(n))
            .collect();
            ScanOptions {
                root: root.to_path_buf(),
                exclude,
                one_volume: true,
            }
        }
    }
}

#[derive(Debug, Default)]
pub struct ScanProgress {
    pub entries: AtomicU64,
    pub cancelled: AtomicBool,
}

#[derive(Debug, Clone, Default)]
pub struct ScanStats {
    pub entries: u64,
    pub denied: u64,
    pub elapsed: Duration,
}

#[derive(Debug)]
pub enum ScanError {
    Cancelled,
    Root(FsError),
}

/// One folder's children, sorted by name, with the subfolders' own nodes.
struct Node {
    recs: Vec<Record>,
    /// For each rec index that is a descended folder, its node (same order as recs).
    kids: Vec<Option<Node>>,
}

struct Ctx<'a> {
    opts: &'a ScanOptions,
    progress: &'a ScanProgress,
    root_dev: u64,
    denied: AtomicU64,
}

fn read_node(ctx: &Ctx, dir: &Path) -> Node {
    if ctx.progress.cancelled.load(Ordering::Relaxed) {
        return Node {
            recs: Vec::new(),
            kids: Vec::new(),
        };
    }
    let mut entries = match read_dir_bulk(dir) {
        Ok(v) => v,
        Err(FsError::PermissionDenied(_)) => {
            ctx.denied.fetch_add(1, Ordering::Relaxed);
            Vec::new()
        }
        Err(_) => Vec::new(), // vanished or unreadable: index it as empty
    };
    entries.retain(|e| !ctx.opts.exclude.iter().any(|x| x == &e.path));
    entries.sort_unstable_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
    ctx.progress
        .entries
        .fetch_add(entries.len() as u64, Ordering::Relaxed);
    let descend: Vec<Option<PathBuf>> = entries
        .iter()
        .map(|e| {
            let is_dir =
                e.flags.contains(EntryFlags::DIR) && !e.flags.contains(EntryFlags::SYMLINK);
            let same_dev = !ctx.opts.one_volume || e.dev == ctx.root_dev;
            (is_dir && same_dev).then(|| e.path.clone())
        })
        .collect();
    let recs: Vec<Record> = entries.iter().map(Record::from_entry).collect();
    drop(entries);
    let kids: Vec<Option<Node>> = descend
        .into_par_iter()
        .map(|p| p.map(|p| read_node(ctx, &p)))
        .collect();
    Node { recs, kids }
}

fn assemble(b: &mut IndexBuilder, parent: u32, node: Node) {
    for (rec, kid) in node.recs.into_iter().zip(node.kids) {
        let id = b.push(parent, rec);
        if let Some(k) = kid {
            assemble(b, id, k);
        }
    }
}

/// Index everything under `opts.root`.
pub fn scan(
    opts: &ScanOptions,
    progress: &ScanProgress,
) -> Result<(IndexData, ScanStats), ScanError> {
    let start = Instant::now();
    let root_dev = std::fs::metadata(&opts.root)
        .map(|m| std::os::unix::fs::MetadataExt::dev(&m))
        .map_err(|e| ScanError::Root(FsError::Io(e)))?;
    let ctx = Ctx {
        opts,
        progress,
        root_dev,
        denied: AtomicU64::new(0),
    };
    if progress.cancelled.load(Ordering::Relaxed) {
        return Err(ScanError::Cancelled);
    }
    let tree = read_node(&ctx, &opts.root);
    if progress.cancelled.load(Ordering::Relaxed) {
        return Err(ScanError::Cancelled);
    }
    let mut b = IndexBuilder::new(opts.root.clone());
    assemble(&mut b, 0, tree);
    let data = b.finish();
    let stats = ScanStats {
        entries: crate::Columns::len(&data) as u64 - 1,
        denied: ctx.denied.load(Ordering::Relaxed),
        elapsed: start.elapsed(),
    };
    Ok((data, stats))
}
