//! Duplicates: same size (from the index) → BLAKE3 of the first and last 64 KB → full BLAKE3 →
//! byte-for-byte confirmation. Hard links are one file, not duplicates. Cloud-only files are
//! never read.

use crate::walk::{Found, Lite, WalkOptions, walk_files};
use index::{Columns, Index};
use rayon::prelude::*;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const WINDOW: u64 = 64 * 1024;
const CHUNK: usize = 1 << 20;

#[derive(Debug, Clone, Default)]
pub struct DupOptions {
    pub walk: WalkOptions,
    /// Smallest file considered (files of 0 bytes never are).
    pub min_size: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DupGroup {
    pub size: u64,
    pub files: Vec<Found>,
}

impl DupGroup {
    /// Bytes held by the copies beyond the first (before APFS clone sharing is checked).
    pub fn wasted(&self) -> u64 {
        self.size * (self.files.len() as u64).saturating_sub(1)
    }
}

#[derive(Debug, Default)]
pub struct DupProgress {
    pub files_total: AtomicU64,
    pub files_done: AtomicU64,
    pub bytes_hashed: AtomicU64,
}

/// Local, non-package files grouped by exact size; only sizes shared by two or more files.
pub fn size_candidates<C: Columns>(
    idx: &Index<C>,
    o: &DupOptions,
    cancel: &AtomicBool,
) -> Vec<Vec<Found>> {
    let min = o.min_size.max(1);
    let mut walk = o.walk.clone();
    walk.min_file_bytes = walk.min_file_bytes.max(min);
    let wanted = |l: &Lite| !l.flags.is_dir() && !l.flags.is_dataless() && l.size >= min;
    // Pass 1 counts sizes without building a single path; pass 2 builds items only for sizes
    // seen twice or more. Holding every file of the scope at once took hundreds of MB, and
    // that much transient heap stayed fragmented (and counted) after the window closed.
    let counts: std::cell::RefCell<HashMap<u64, u32>> = Default::default();
    walk_files(
        idx,
        &walk,
        cancel,
        |l| {
            if wanted(l) {
                *counts.borrow_mut().entry(l.size).or_default() += 1;
            }
            false
        },
        |_| {},
    );
    let mut counts = counts.into_inner();
    counts.retain(|_, n| *n > 1);
    let mut by_size: HashMap<u64, Vec<Found>> = HashMap::new();
    walk_files(
        idx,
        &walk,
        cancel,
        |l| wanted(l) && counts.contains_key(&l.size),
        |f| by_size.entry(f.size).or_default().push(f),
    );
    drop(counts);
    let mut v: Vec<Vec<Found>> = by_size.into_values().filter(|g| g.len() > 1).collect();
    v.sort_by_key(|g| std::cmp::Reverse(g[0].size));
    v
}

fn head_tail(p: &Path, size: u64, prog: &DupProgress) -> Option<[u8; 32]> {
    let mut f = File::open(p).ok()?;
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0u8; WINDOW as usize];
    let n = WINDOW.min(size) as usize;
    f.read_exact(&mut buf[..n]).ok()?;
    h.update(&buf[..n]);
    if size > WINDOW {
        let start = size.saturating_sub(WINDOW).max(WINDOW);
        f.seek(SeekFrom::Start(start)).ok()?;
        let m = (size - start) as usize;
        f.read_exact(&mut buf[..m]).ok()?;
        h.update(&buf[..m]);
    }
    prog.bytes_hashed
        .fetch_add(size.min(2 * WINDOW), Ordering::Relaxed);
    Some(*h.finalize().as_bytes())
}

fn full_hash(p: &Path, prog: &DupProgress, cancel: &AtomicBool) -> Option<[u8; 32]> {
    let mut f = File::open(p).ok()?;
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0u8; CHUNK];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        prog.bytes_hashed.fetch_add(n as u64, Ordering::Relaxed);
    }
    Some(*h.finalize().as_bytes())
}

fn same_bytes(a: &Path, b: &Path, cancel: &AtomicBool) -> bool {
    let (Ok(mut fa), Ok(mut fb)) = (File::open(a), File::open(b)) else {
        return false;
    };
    let mut ba = vec![0u8; CHUNK];
    let mut bb = vec![0u8; CHUNK];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        let na = match fa.read(&mut ba) {
            Ok(n) => n,
            Err(_) => return false,
        };
        if na == 0 {
            return fb.read(&mut bb).is_ok_and(|n| n == 0);
        }
        if fb.read_exact(&mut bb[..na]).is_err() || ba[..na] != bb[..na] {
            return false;
        }
    }
}

/// Split `files` into sets with equal keys (unreadable files drop out).
fn split_by<K: std::hash::Hash + Eq>(
    files: Vec<Found>,
    key: impl Fn(&Found) -> Option<K>,
) -> Vec<Vec<Found>> {
    let mut m: HashMap<K, Vec<Found>> = HashMap::new();
    for f in files {
        if let Some(k) = key(&f) {
            m.entry(k).or_default().push(f);
        }
    }
    m.into_values().filter(|g| g.len() > 1).collect()
}

fn confirm_group(files: Vec<Found>, prog: &DupProgress, cancel: &AtomicBool) -> Vec<DupGroup> {
    let size = files[0].size;
    let n = files.len() as u64;
    // One entry per inode (hard links are the same file), and only files still that size.
    let mut seen = std::collections::HashSet::new();
    // The stat is taken now, at hash time, so the list shows (and the Trash re-checks) the
    // file as it was hashed, even where the index only tracks folder totals.
    let files: Vec<Found> = files
        .into_iter()
        .filter_map(|mut f| {
            let m = std::fs::symlink_metadata(&f.path).ok()?;
            if !(m.is_file() && m.len() == size && seen.insert((m.dev(), m.ino()))) {
                return None;
            }
            f.mtime = index::to_stamp(m.modified().ok());
            f.alloc = m.blocks() * 512;
            Some(f)
        })
        .collect();
    let mut out = Vec::new();
    if files.len() > 1 && !cancel.load(Ordering::Relaxed) {
        for g in split_by(files, |f| head_tail(&f.path, size, prog)) {
            let sets = if size > 2 * WINDOW {
                split_by(g, |f| full_hash(&f.path, prog, cancel))
            } else {
                vec![g] // the two windows covered the whole file
            };
            for mut s in sets {
                let first = s[0].path.clone();
                let mut keep = vec![s.remove(0)];
                keep.extend(s.into_iter().filter(|f| same_bytes(&first, &f.path, cancel)));
                if keep.len() > 1 && !cancel.load(Ordering::Relaxed) {
                    keep.sort_by(|a, b| a.path.cmp(&b.path));
                    out.push(DupGroup { size, files: keep });
                }
            }
        }
    }
    prog.files_done.fetch_add(n, Ordering::Relaxed);
    out
}

/// Confirm which same-size candidates really are identical. Largest waste first.
pub fn find_duplicates(
    cands: Vec<Vec<Found>>,
    prog: &DupProgress,
    cancel: &AtomicBool,
) -> Vec<DupGroup> {
    prog.files_total.store(
        cands.iter().map(|g| g.len() as u64).sum(),
        Ordering::Relaxed,
    );
    let mut out: Vec<DupGroup> = cands
        .into_par_iter()
        .flat_map_iter(|g| {
            if cancel.load(Ordering::Relaxed) {
                Vec::new()
            } else {
                confirm_group(g, prog, cancel)
            }
        })
        .collect();
    if cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }
    out.sort_by(|a, b| {
        b.wasted()
            .cmp(&a.wasted())
            .then_with(|| a.files[0].path.cmp(&b.files[0].path))
    });
    out
}

/// The copy kept by default: the oldest created, then the shortest path, then by name.
pub fn default_keep(g: &DupGroup) -> usize {
    g.files
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| {
            let age = |f: &Found| if f.ctime == 0 { u32::MAX } else { f.ctime };
            age(a)
                .cmp(&age(b))
                .then_with(|| a.path.as_os_str().len().cmp(&b.path.as_os_str().len()))
                .then_with(|| a.path.cmp(&b.path))
        })
        .map_or(0, |(i, _)| i)
}

/// The last check before trashing duplicates. `sets` are whole duplicate sets (preferred copy
/// to keep first). For each set: if the copies left unticked are gone or changed, none of its
/// ticked copies go; if every copy is ticked, the first is kept. Never trashes all copies.
pub fn guard_copies(
    checked: Vec<crate::Item>,
    sets: &[Vec<crate::Item>],
) -> (Vec<crate::Item>, Vec<(std::path::PathBuf, String)>) {
    use std::collections::HashSet;
    let ticked: HashSet<&Path> = checked.iter().map(|i| i.path.as_path()).collect();
    let mut hold: HashSet<std::path::PathBuf> = HashSet::new();
    let mut skipped = Vec::new();
    for set in sets {
        let kept: Vec<&crate::Item> = set
            .iter()
            .filter(|i| !ticked.contains(i.path.as_path()))
            .collect();
        let going: Vec<&crate::Item> = set
            .iter()
            .filter(|i| ticked.contains(i.path.as_path()))
            .collect();
        if going.is_empty() {
            continue;
        }
        if kept.is_empty() {
            let first = going[0];
            hold.insert(first.path.clone());
            skipped.push((
                first.path.clone(),
                "kept so that one copy remains".to_string(),
            ));
        } else if !kept.iter().any(|k| crate::verify(k).is_ok()) {
            for g in going {
                hold.insert(g.path.clone());
                skipped.push((
                    g.path.clone(),
                    "the copy being kept is missing or changed".to_string(),
                ));
            }
        }
    }
    let go = checked.into_iter().filter(|i| !hold.contains(&i.path)).collect();
    (go, skipped)
}
