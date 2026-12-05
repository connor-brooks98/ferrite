//! Free Up Space before the index is ready: size a fixed catalog of known heavy developer and
//! cache folders straight from disk, so the first results come in seconds instead of after the
//! first full index build. Reports sizes only; acting on them goes through the same checklist,
//! confirmation and Trash as the full results, which replace these once the index is ready.

use crate::checklist::{Checklist, Group, Item};
use crate::freeup::{Candidate, Category, DEV_CACHE_PARENTS, DEV_CACHES, freeup_checklist, plural};
use crate::walk::Found;
use fs_core::{Entry, EntryFlags, Kind, read_dir_bulk};
use rayon::prelude::*;
use std::collections::HashSet;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::UNIX_EPOCH;

const MB: u64 = 1_000_000;

/// Big folders that are the user's call (relative to Home), and what they hold.
const BIG: &[(&str, &str)] = &[
    ("Library/Developer/CoreSimulator/Devices", "Simulator devices and their apps; remove unused ones in Xcode"),
    ("Library/Developer/Xcode/Archives", "Xcode archives; keep any you may need to resubmit or symbolicate"),
    ("Library/Containers/com.docker.docker/Data/vms", "Docker's disk: all images, containers and volumes; prune them in Docker instead"),
    (".cache/huggingface", "Hugging Face models and datasets; downloaded again when needed"),
    (".ollama/models", "Ollama models; pulled again when needed"),
    (".gradle/caches", "Gradle caches; downloaded again when needed"),
    ("Library/pnpm/store", "pnpm store; fetched again when needed"),
    (".pnpm-store", "pnpm store; fetched again when needed"),
    (".bun/install/cache", "Bun cache; fetched again when needed"),
    (".rustup/toolchains", "Rust toolchains; installed again with rustup"),
];
const CACHES_REASON: &str = "App cache; the app rebuilds it, though some keep offline data in it";
const NODE_REASON: &str = "npm packages; npm install brings them back";
/// How deep under Home to look for `node_modules` and Rust `target` folders.
const PROJECT_DEPTH: usize = 4;

/// What one sizing walk adds up.
#[derive(Default)]
struct Tally {
    size: AtomicU64,
    alloc: AtomicU64,
    newest: AtomicU64,
}

/// Shared limits: entries read so far against the cap (all walks together), and cancel; and
/// where the walk may go: Home's volume, under Home, never through a symlink.
struct Walk<'a> {
    home: PathBuf,
    real_home: PathBuf,
    dev: u64,
    read: AtomicU64,
    cap: u64,
    capped: AtomicBool,
    cancel: &'a AtomicBool,
    scanned: &'a AtomicU64,
}

impl Walk<'_> {
    fn stop(&self) -> bool {
        self.cancel.load(Relaxed) || self.capped.load(Relaxed)
    }

    /// Is `p` really where its path says, under Home on Home's volume? False when `p` or any
    /// folder between Home and it is a symlink (or `p` is missing).
    fn inside(&self, p: &Path) -> bool {
        let (Ok(rel), Ok(real), Ok(md)) = (p.strip_prefix(&self.home), p.canonicalize(), std::fs::symlink_metadata(p)) else {
            return false;
        };
        let want = self.real_home.join(rel);
        md.dev() as u32 as u64 == self.dev
            && (real == want || real.to_string_lossy().to_lowercase() == want.to_string_lossy().to_lowercase())
    }

    /// Read `dir`, charging its entries to the budget. None when stopped or unreadable.
    fn read(&self, dir: &Path) -> Option<Vec<Entry>> {
        if self.stop() {
            return None;
        }
        let v = read_dir_bulk(dir).ok()?;
        let n = v.len() as u64;
        if self.read.fetch_add(n, Relaxed) + n > self.cap {
            self.capped.store(true, Relaxed);
        }
        self.scanned.fetch_add(n, Relaxed);
        Some(v)
    }

    /// Add up everything under `dir` on Home's volume, in parallel, without following symlinks
    /// or entering mounts.
    fn tally(&self, dir: &Path, t: &Tally) {
        let Some(list) = self.read(dir) else { return };
        let mut subdirs = Vec::new();
        for e in list {
            t.newest.fetch_max(secs(&e), Relaxed);
            if e.flags.contains(EntryFlags::SYMLINK) {
                continue;
            }
            if e.flags.is_dir() {
                if e.dev == self.dev {
                    subdirs.push(e.path);
                }
            } else {
                t.size.fetch_add(e.size, Relaxed);
                t.alloc.fetch_add(e.alloc_size, Relaxed);
            }
        }
        subdirs.par_iter().for_each(|d| self.tally(d, t));
    }

    /// `p` sized as a Found (None if missing, a symlink, or stopped before it started).
    fn found(&self, p: &Path) -> Option<Found> {
        if self.stop() || !self.inside(p) {
            return None;
        }
        let md = std::fs::symlink_metadata(p).ok()?;
        let name = p.file_name()?.to_string_lossy().into_owned();
        let mut flags = EntryFlags::empty();
        let (size, alloc, newest) = if md.is_dir() {
            flags.insert(EntryFlags::DIR);
            let t = Tally::default();
            t.newest.store(md.mtime().max(0) as u64, Relaxed);
            self.tally(p, &t);
            (t.size.into_inner(), t.alloc.into_inner(), t.newest.into_inner())
        } else {
            (md.len(), md.blocks() * 512, md.mtime().max(0) as u64)
        };
        let stamp = |s: u64| index::to_stamp(Some(UNIX_EPOCH + std::time::Duration::from_secs(s)));
        Some(Found {
            path: p.to_path_buf(),
            kind: if md.is_dir() { Kind::Folder } else { fs_core::kind_for(&name, flags) },
            name,
            flags,
            size,
            alloc,
            mtime: stamp(newest),
            ctime: 0,
            added: 0,
        })
    }

    /// Folders under `home` (to `PROJECT_DEPTH`) named `node_modules`, and `target` folders
    /// next to a `Cargo.toml`. Skips ~/Library, hidden folders, packages and other volumes.
    fn projects(&self, home: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let dev = self.dev;
        let (mut node, mut targets) = (Vec::new(), Vec::new());
        let mut level = vec![home.to_path_buf()];
        for _ in 0..PROJECT_DEPTH {
            let lists: Vec<(PathBuf, Vec<Entry>)> = level
                .par_iter()
                .filter_map(|d| Some((d.clone(), self.read(d)?)))
                .collect();
            level = Vec::new();
            for (dir, list) in lists {
                let cargo = list.iter().any(|e| e.name == "Cargo.toml" && !e.flags.is_dir());
                for e in list {
                    let f = e.flags;
                    if !f.is_dir() || f.is_package() || f.contains(EntryFlags::SYMLINK) || e.dev != dev {
                        continue;
                    }
                    if e.name.starts_with('.') || (dir == home && matches!(e.name.as_str(), "Library" | "Applications")) {
                        continue;
                    }
                    match e.name.as_str() {
                        "node_modules" => node.push(e.path),
                        "target" if cargo => targets.push(e.path),
                        _ => level.push(e.path),
                    }
                }
            }
        }
        (node, targets)
    }
}

fn secs(e: &Entry) -> u64 {
    e.modified.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Size the catalog under `home`. Reads at most `cap` entries in all (then sizes are lower
/// bounds and the flag is true); stops early when `cancel` is set. `scanned` counts entries read.
pub fn quick_freeup(home: &Path, now_unix: i64, cancel: &AtomicBool, scanned: &AtomicU64, cap: u64) -> (Checklist, bool) {
    let Ok(real_home) = home.canonicalize() else {
        return (Checklist::default(), false);
    };
    let w = Walk {
        home: home.to_path_buf(),
        real_home,
        dev: std::fs::metadata(home).map_or(0, |m| m.dev() as u32 as u64),
        read: AtomicU64::new(0),
        cap,
        capped: AtomicBool::new(false),
        cancel,
        scanned,
    };

    // What to size: (path, reason, group). Group 0: developer caches (as in the full list),
    // 1: Rust build folders, 2: the user's call.
    let mut jobs: Vec<(PathBuf, String, u8)> = Vec::new();
    for (rel, why) in DEV_CACHES {
        jobs.push((home.join(rel), (*why).into(), 0));
    }
    // Parents are listed only when they're really under Home (their children are checked again
    // when sized).
    let listed_dir = |p: &Path| if w.inside(p) { w.read(p).unwrap_or_default() } else { Vec::new() };
    for (rel, why) in DEV_CACHE_PARENTS {
        for e in listed_dir(&home.join(rel)) {
            jobs.push((e.path, (*why).into(), 0));
        }
    }
    let (node, targets) = w.projects(home);
    jobs.extend(targets.into_iter().map(|p| (p, String::new(), 1)));
    for (rel, why) in BIG {
        jobs.push((home.join(rel), (*why).into(), 2));
    }
    jobs.extend(node.into_iter().map(|p| (p, NODE_REASON.into(), 2)));
    let caches = home.join("Library/Caches");
    let listed: HashSet<PathBuf> = jobs.iter().map(|j| j.0.clone()).collect();
    for e in listed_dir(&caches) {
        if e.flags.is_dir() && !e.flags.contains(EntryFlags::SYMLINK) && !listed.contains(&e.path) {
            jobs.push((e.path, CACHES_REASON.into(), 3));
        }
    }

    let sized: Vec<(Found, String, u8)> = jobs
        .into_par_iter()
        .filter_map(|(p, why, g)| Some((w.found(&p)?, why, g)))
        .collect();
    let mut cats: Vec<(Category, Vec<Candidate>)> = vec![(Category::DevCaches, Vec::new()), (Category::RustTargets, Vec::new())];
    let mut big = Vec::new();
    for (found, why, g) in sized {
        let min = match g {
            0 | 1 => 1,
            3 => 100 * MB,
            _ => if why == NODE_REASON { 10 * MB } else { MB },
        };
        if found.alloc < min {
            continue;
        }
        match g {
            0 => cats[0].1.push(Candidate { found, reason: why }),
            1 => {
                // As in the full list: only targets nothing was built into for 30 days.
                let days = found.touched_unix().map_or(0, |t| (now_unix - t) / 86_400);
                if days >= 30 {
                    let reason = format!("Nothing built for {}", plural(days, "day"));
                    cats[1].1.push(Candidate { found, reason });
                }
            }
            // View only: these hold data that isn't rebuilt (Docker volumes, archives, models).
            _ => big.push(Item {
                bytes: found.alloc,
                size: found.size,
                mtime: found.mtime,
                detail: why,
                checked: false,
                kind: found.kind,
                flags: found.flags,
                name: found.name,
                path: found.path,
                dest: None,
            }),
        }
    }
    let capped = w.capped.load(Relaxed);
    if capped {
        cats[1].1.clear(); // a capped walk may have missed the newest build: no age to report
    }
    let mut list = freeup_checklist(cats, |f| f.alloc);
    if !big.is_empty() {
        big.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
        list.groups.push(Group {
            title: "Big developer and cache folders".into(),
            note: "Sizes only: use Show in Ferrite to look inside".into(),
            view_only: true,
            items: big,
            ..Default::default()
        });
    }
    if cancel.load(Relaxed) {
        return (Checklist::default(), false);
    }
    (list, capped)
}
