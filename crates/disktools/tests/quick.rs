//! Free Up Space's quick look (before the index is ready): sizes straight from disk.

use disktools::{Checklist, quick_freeup};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64};
use tempfile::TempDir;

const MB: usize = 1_000_000;

fn file(p: &Path, bytes: usize) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, vec![7u8; bytes]).unwrap();
}

fn age(p: &Path, days: u64) {
    let t = std::time::SystemTime::now() - std::time::Duration::from_secs(days * 86_400);
    if p.is_dir() {
        for e in fs::read_dir(p).unwrap() {
            age(&e.unwrap().path(), days);
        }
    }
    fs::File::open(p).unwrap().set_modified(t).unwrap();
}

fn home() -> TempDir {
    let t = TempDir::new().unwrap();
    let h = t.path();
    file(&h.join("Library/Developer/Xcode/DerivedData/App-abc/Build/x.o"), 2 * MB);
    file(&h.join("Library/Caches/pip/http/blob"), MB + 1);
    file(&h.join(".ollama/models/blobs/sha256-1"), 3 * MB);
    file(&h.join("Projects/web/node_modules/left-pad/big.js"), 11 * MB);
    file(&h.join("Projects/a/b/c/d/e/node_modules/deep.js"), 11 * MB); // too deep
    file(&h.join("Projects/rs/Cargo.toml"), 10);
    file(&h.join("Projects/rs/target/debug/app"), 2 * MB);
    age(&h.join("Projects/rs/target"), 40);
    file(&h.join("Projects/fresh/Cargo.toml"), 10);
    file(&h.join("Projects/fresh/target/debug/app"), 2 * MB); // built today
    file(&h.join("Other/huge/blob"), 5 * MB);
    std::os::unix::fs::symlink(h.join("Other"), h.join("Projects/link")).unwrap();
    t
}

fn run(h: &Path, cap: u64) -> (Checklist, bool) {
    quick_freeup(h, now(), &AtomicBool::new(false), &AtomicU64::new(0), cap)
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn find<'a>(l: &'a Checklist, rel: &str, h: &Path) -> Option<(&'a str, &'a disktools::Item)> {
    let p = h.join(rel);
    l.groups
        .iter()
        .find_map(|g| g.items.iter().find(|i| i.path == p).map(|i| (g.title.as_str(), i)))
}

#[test]
fn sizes_known_hotspots_from_disk() {
    let t = home();
    let h = t.path();
    let (l, capped) = run(h, 1_000_000);
    assert!(!capped);

    let (g, i) = find(&l, "Library/Developer/Xcode/DerivedData/App-abc", h).expect("DerivedData child");
    assert_eq!(g, "Developer caches");
    assert!(i.checked, "safe caches are ticked as in the full list");
    assert!(i.bytes >= 2 * MB as u64);

    let (g, _) = find(&l, "Library/Caches/pip", h).expect("pip cache");
    assert_eq!(g, "Developer caches");

    let (g, i) = find(&l, "Projects/rs/target", h).expect("old Rust target");
    assert_eq!(g, "Rust build folders");
    assert!(!i.checked);
    assert!(find(&l, "Projects/fresh/target", h).is_none(), "recently built target is kept out");

    for rel in [".ollama/models", "Projects/web/node_modules"] {
        let (g, i) = find(&l, rel, h).unwrap_or_else(|| panic!("{rel} missing"));
        assert!(!i.checked, "{rel} is your call");
        assert!(g.contains("Big"), "{rel} in {g}");
        assert!(i.bytes >= 3 * MB as u64);
    }
    assert!(find(&l, "Projects/a/b/c/d/e/node_modules", h).is_none(), "too deep");
    assert!(find(&l, "Projects/link", h).is_none());
    assert!(find(&l, "Other/huge", h).is_none());

    // Only reports: nothing on disk changed.
    assert!(h.join("Projects/web/node_modules/left-pad/big.js").exists());
    assert!(h.join("Library/Caches/pip/http/blob").exists());
}

#[test]
fn capped_and_cancelled_walks_stop() {
    let t = home();
    let (_, capped) = run(t.path(), 3);
    assert!(capped);
    let (l, _) = quick_freeup(t.path(), now(), &AtomicBool::new(true), &AtomicU64::new(0), 1_000_000);
    assert_eq!(l.len(), 0);
}

/// Timing on this Mac's real Home (read-only): `cargo test --release -p disktools --test quick
/// -- --ignored --nocapture`.
#[test]
#[ignore]
fn real_home_timing() {
    let home = std::path::PathBuf::from(std::env::var("HOME").unwrap());
    let scanned = AtomicU64::new(0);
    let t = std::time::Instant::now();
    let (l, capped) = quick_freeup(&home, now(), &AtomicBool::new(false), &scanned, 3_000_000);
    let total: u64 = l.groups.iter().flat_map(|g| &g.items).map(|i| i.bytes).sum();
    eprintln!(
        "quick look: {} items, {:.2} GB, {} entries read, capped {capped}, {:.2} s",
        l.len(),
        total as f64 / 1e9,
        scanned.into_inner(),
        t.elapsed().as_secs_f64()
    );
    for g in &l.groups {
        let b: u64 = g.items.iter().map(|i| i.bytes).sum();
        eprintln!("  {}: {} items, {:.2} GB", g.title, g.items.len(), b as f64 / 1e9);
    }
}

#[test]
fn never_follows_symlinked_catalog_roots_or_parents() {
    let t = TempDir::new().unwrap();
    let elsewhere = TempDir::new().unwrap();
    let h = t.path();
    let e = elsewhere.path();
    // DerivedData itself is a symlink to another place (an external SSD, say).
    file(&e.join("DerivedData/Other-xyz/x.o"), 2 * MB);
    fs::create_dir_all(h.join("Library/Developer/Xcode")).unwrap();
    std::os::unix::fs::symlink(e.join("DerivedData"), h.join("Library/Developer/Xcode/DerivedData")).unwrap();
    // A parent of a catalog root is a symlink: ~/.ollama -> elsewhere.
    file(&e.join("ollama/models/blob"), 3 * MB);
    std::os::unix::fs::symlink(e.join("ollama"), h.join(".ollama")).unwrap();
    // The catalog root itself is a symlink.
    file(&e.join("pip/blob"), 2 * MB);
    fs::create_dir_all(h.join("Library/Caches")).unwrap();
    std::os::unix::fs::symlink(e.join("pip"), h.join("Library/Caches/pip")).unwrap();
    // A real one still counts.
    file(&h.join("Library/Caches/Yarn/blob"), 2 * MB);

    let (l, _) = run(h, 1_000_000);
    let names: Vec<String> = l.groups.iter().flat_map(|g| &g.items).map(|i| i.path.display().to_string()).collect();
    assert!(find(&l, "Library/Caches/Yarn", h).is_some(), "{names:?}");
    for rel in [
        "Library/Developer/Xcode/DerivedData/Other-xyz",
        ".ollama/models",
        "Library/Caches/pip",
    ] {
        assert!(find(&l, rel, h).is_none(), "{rel} reached through a symlink: {names:?}");
    }
    assert!(names.iter().all(|n| !n.contains(&*e.to_string_lossy())), "{names:?}");
}

#[test]
fn big_folders_are_view_only() {
    let t = home();
    let (l, _) = run(t.path(), 1_000_000);
    let g = l.groups.iter().find(|g| g.title.contains("Big")).expect("big group");
    assert!(g.view_only);
    assert!(l.checked().iter().all(|i| !i.path.starts_with(t.path().join(".ollama"))));
}

#[test]
fn capped_walk_reports_no_rust_target_age() {
    let t = home();
    // Enough budget to reach the project folders, not enough to size everything.
    let mut capped_runs = 0;
    for cap in [10, 20, 30, 40] {
        let (l, capped) = run(t.path(), cap);
        if capped {
            capped_runs += 1;
            assert!(!l.groups.iter().any(|g| g.title == "Rust build folders"), "cap {cap}");
        }
    }
    assert!(capped_runs > 0);
}
