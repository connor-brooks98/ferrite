use disktools::{KindFilter, LargeOptions, WalkOptions, default_excluded, large_files};
use fs_core::{EntryFlags, Kind};
use index::{Index, IndexBuilder, IndexData, Record, ScanOptions, ScanProgress, scan};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, UNIX_EPOCH};

const NOW: i64 = 1_800_000_000;
const DAY: u64 = 86_400;

fn rec(name: &str, dir: bool, size: u64, age_days: u64) -> Record {
    let mut flags = if dir {
        EntryFlags::DIR
    } else {
        EntryFlags::empty()
    };
    if name.starts_with('.') {
        flags.insert(EntryFlags::DOTFILE);
    }
    if dir && (name.ends_with(".app") || name.ends_with(".photoslibrary")) {
        flags.insert(EntryFlags::PACKAGE);
    }
    Record {
        name: name.into(),
        flags,
        kind: fs_core::kind_for(name, flags),
        size,
        alloc_size: size,
        mtime: Some(UNIX_EPOCH + Duration::from_secs(NOW as u64 - age_days * DAY)),
        ctime: None,
        added: None,
    }
}

const MB: u64 = 1_000_000;

/// /: System/huge.bin, private/var/swap, Users/me/{movie.mov 900MB (400d), notes.txt 200MB,
/// .cache.bin 300MB, Big.app/Contents/{a 2GB, b 1GB}, Downloads/{setup.dmg 150MB (100d),
/// cloud.mov 5GB dataless, small.zip 1MB}, .Trash/old.mov 800MB}
fn sample() -> Index<IndexData> {
    let mut b = IndexBuilder::new(PathBuf::from("/"));
    let sys = b.push(0, rec("System", true, 0, 0));
    b.push(sys, rec("huge.bin", false, 9000 * MB, 0));
    let users = b.push(0, rec("Users", true, 0, 0));
    let me = b.push(users, rec("me", true, 0, 0));
    let trash = b.push(me, rec(".Trash", true, 0, 0));
    b.push(trash, rec("old.mov", false, 800 * MB, 0));
    b.push(me, rec(".cache.bin", false, 300 * MB, 0));
    let app = b.push(me, rec("Big.app", true, 0, 0));
    let c = b.push(app, rec("Contents", true, 0, 0));
    b.push(c, rec("a", false, 2000 * MB, 0));
    b.push(c, rec("b", false, 1000 * MB, 0));
    let dl = b.push(me, rec("Downloads", true, 0, 0));
    let mut cloud = rec("cloud.mov", false, 5000 * MB, 0);
    cloud.flags.insert(EntryFlags::DATALESS);
    cloud.alloc_size = 0;
    b.push(dl, cloud);
    b.push(dl, rec("setup.dmg", false, 150 * MB, 100));
    b.push(dl, rec("small.zip", false, MB, 0));
    b.push(me, rec("movie.mov", false, 900 * MB, 400));
    b.push(me, rec("notes.txt", false, 200 * MB, 0));
    let private = b.push(0, rec("private", true, 0, 0));
    let var = b.push(private, rec("var", true, 0, 0));
    b.push(var, rec("swap", false, 4000 * MB, 0));
    Index::new(b.finish(), 0)
}

fn opts(min: u64) -> LargeOptions {
    LargeOptions {
        walk: WalkOptions {
            scope: None,
            excluded: default_excluded(Path::new("/Users/me")),
            include_hidden: true,
            ..Default::default()
        },
        min_bytes: min,
        kind: KindFilter::Any,
        older_than_days: None,
        now_unix: NOW,
        limit: 100,
    }
}

fn names(v: &[disktools::Found]) -> Vec<String> {
    v.iter().map(|f| f.name.clone()).collect()
}

#[test]
fn large_files_sorted_and_thresholded() {
    let idx = sample();
    let r = large_files(&idx, &opts(180 * MB), &AtomicBool::new(false));
    assert_eq!(
        names(&r),
        ["Big.app", "movie.mov", ".cache.bin", "notes.txt"],
        "largest first, threshold applied, system and Trash excluded"
    );
}

#[test]
fn packages_are_single_items() {
    let idx = sample();
    let r = large_files(&idx, &opts(MB), &AtomicBool::new(false));
    let app = r.iter().find(|f| f.name == "Big.app").expect("app listed");
    assert_eq!(app.size, 3000 * MB);
    assert!(app.alloc >= 3000 * MB && app.alloc < 3000 * MB + 8192, "allocated, in 4 KiB units");
    assert!(app.flags.is_package());
    assert!(!r.iter().any(|f| f.name == "a" || f.name == "b"));
}

#[test]
fn excluded_and_hidden_skipped() {
    let idx = sample();
    let r = large_files(&idx, &opts(MB), &AtomicBool::new(false));
    for n in ["huge.bin", "swap", "old.mov"] {
        assert!(!names(&r).contains(&n.to_string()), "{n} is excluded");
    }
    let mut o = opts(MB);
    o.walk.include_hidden = false;
    let r = large_files(&idx, &o, &AtomicBool::new(false));
    assert!(!names(&r).contains(&".cache.bin".to_string()));
}

#[test]
fn kind_and_age_filters() {
    let idx = sample();
    let mut o = opts(MB);
    o.kind = KindFilter::Videos;
    assert_eq!(names(&large_files(&idx, &o, &AtomicBool::new(false))), ["movie.mov"]);
    let mut o = opts(MB);
    o.older_than_days = Some(90);
    assert_eq!(
        names(&large_files(&idx, &o, &AtomicBool::new(false))),
        ["movie.mov", "setup.dmg"]
    );
    let mut o = opts(MB);
    o.kind = KindFilter::Installers;
    assert_eq!(names(&large_files(&idx, &o, &AtomicBool::new(false))), ["setup.dmg"]);
    let mut o = opts(MB);
    o.kind = KindFilter::Apps;
    assert_eq!(names(&large_files(&idx, &o, &AtomicBool::new(false))), ["Big.app"]);
}

#[test]
fn scope_limits_to_subtree() {
    let idx = sample();
    let mut o = opts(MB);
    o.walk.scope = Some(PathBuf::from("/Users/me/Downloads"));
    assert_eq!(
        names(&large_files(&idx, &o, &AtomicBool::new(false))),
        ["setup.dmg", "small.zip"]
    );
}

#[test]
fn dataless_files_not_listed() {
    let idx = sample();
    let r = large_files(&idx, &opts(MB), &AtomicBool::new(false));
    assert!(!names(&r).contains(&"cloud.mov".to_string()));
}

#[test]
fn limit_keeps_the_largest() {
    let idx = sample();
    let mut o = opts(MB);
    o.limit = 2;
    assert_eq!(names(&large_files(&idx, &o, &AtomicBool::new(false))), ["Big.app", "movie.mov"]);
}

#[test]
fn overlay_files_found_dead_ids_skipped() {
    let t = tempfile::TempDir::new().unwrap();
    let r = t.path().join("r");
    std::fs::create_dir_all(r.join("a")).unwrap();
    std::fs::write(r.join("a/old.bin"), vec![1u8; 300_000]).unwrap();
    std::fs::write(r.join("a/keep.bin"), vec![1u8; 200_000]).unwrap();
    let (d, _) = scan(
        &ScanOptions {
            root: r.clone(),
            exclude: vec![],
            one_volume: true,
        },
        &ScanProgress::default(),
    )
    .unwrap();
    let mut idx = Index::new(d, 0);
    std::fs::remove_file(r.join("a/old.bin")).unwrap();
    std::fs::write(r.join("a/new.bin"), vec![1u8; 500_000]).unwrap();
    idx.refresh_dir(&r.join("a"));
    let mut o = opts(100_000);
    o.walk.excluded.clear();
    o.walk.scope = Some(r.clone());
    let got = large_files(&idx, &o, &AtomicBool::new(false));
    assert_eq!(names(&got), ["new.bin", "keep.bin"]);
    assert_eq!(got[0].path, r.join("a/new.bin"));
    assert_eq!(got[0].kind, Kind::Other);
}

#[test]
fn streaming_reports_progress_then_the_same_result() {
    let mut b = IndexBuilder::new(PathBuf::from("/"));
    let d = b.push(0, rec("data", true, 0, 0));
    for i in 0..20_000u64 {
        b.push(d, rec(&format!("f{i:05}.bin"), false, (i % 997 + 1) * MB, 0));
    }
    let idx = Index::new(b.finish(), 0);
    let mut o = opts(500 * MB);
    o.limit = 50;
    let mut snaps: Vec<(u64, usize)> = Vec::new();
    let mut first_top = None;
    let got = disktools::large_files_streaming(
        &idx,
        &o,
        &AtomicBool::new(false),
        std::time::Duration::ZERO,
        &mut |scanned, top| {
            if first_top.is_none() {
                first_top = Some(top.len());
            }
            assert!(top.windows(2).all(|w| w[0].alloc >= w[1].alloc), "sorted snapshots");
            snaps.push((scanned, top.len()));
        },
    );
    assert!(snaps.len() >= 3, "several progress reports: {snaps:?}");
    assert!(snaps.windows(2).all(|w| w[0].0 <= w[1].0), "scanned only grows");
    assert!(first_top.unwrap() <= 50);
    assert_eq!(got, large_files(&idx, &o, &AtomicBool::new(false)));
}

fn set_mtime(p: &Path, secs: i64) {
    let t = libc::timeval {
        tv_sec: secs,
        tv_usec: 0,
    };
    let c = std::ffi::CString::new(p.to_str().unwrap()).unwrap();
    // SAFETY: valid path and two timevals.
    assert_eq!(unsafe { libc::utimes(c.as_ptr(), [t, t].as_ptr()) }, 0);
}

/// Build folders (`target`, `node_modules`…) and ~/Library only track sizes in the overlay, so
/// the walk must read a changed one from disk instead of trusting its stale base rows.
#[test]
fn size_only_folder_changes_come_from_disk() {
    let t = tempfile::TempDir::new().unwrap();
    let r = t.path().join("r");
    let deps = r.join("proj/target/debug/deps");
    std::fs::create_dir_all(&deps).unwrap();
    std::fs::write(deps.join("libx.rlib"), vec![1u8; 300_000]).unwrap();
    std::fs::write(deps.join("same.rmeta"), vec![1u8; 200_000]).unwrap();
    std::fs::write(deps.join("gone.rlib"), vec![1u8; 250_000]).unwrap();
    set_mtime(&deps.join("libx.rlib"), 1_700_000_000);
    let (d, _) = scan(
        &ScanOptions {
            root: r.clone(),
            exclude: vec![],
            one_volume: true,
        },
        &ScanProgress::default(),
    )
    .unwrap();
    let mut idx = Index::new(d, 0);
    // A rebuild after the base was written: rewritten, removed and new files.
    std::fs::write(deps.join("libx.rlib"), vec![2u8; 400_000]).unwrap();
    set_mtime(&deps.join("libx.rlib"), 1_750_000_000);
    std::fs::remove_file(deps.join("gone.rlib")).unwrap();
    std::fs::write(deps.join("new.rlib"), vec![3u8; 350_000]).unwrap();
    idx.apply(index::WatchEvent::DirChanged(deps.clone()));
    assert_eq!(idx.overlay_len(), 0, "a size-only area keeps no listing");
    let mut o = opts(100_000);
    o.walk.excluded.clear();
    o.walk.scope = Some(r.clone());
    let got = large_files(&idx, &o, &AtomicBool::new(false));
    assert_eq!(names(&got), ["libx.rlib", "new.rlib", "same.rmeta"]);
    let m = std::fs::metadata(deps.join("libx.rlib")).unwrap();
    assert_eq!(got[0].size, 400_000);
    assert_eq!(got[0].mtime, index::to_stamp(m.modified().ok()));
    assert_eq!(got[1].path, deps.join("new.rlib"));
}

/// A changed build folder too small to hold a match isn't read from disk, but its stale base
/// rows must still be dropped (the big file there shrank).
#[test]
fn small_changed_folder_drops_stale_rows() {
    let t = tempfile::TempDir::new().unwrap();
    let r = t.path().join("r");
    let deps = r.join("p/target/deps");
    std::fs::create_dir_all(&deps).unwrap();
    std::fs::write(deps.join("big.rlib"), vec![1u8; 300_000]).unwrap();
    let (d, _) = scan(
        &ScanOptions {
            root: r.clone(),
            exclude: vec![],
            one_volume: true,
        },
        &ScanProgress::default(),
    )
    .unwrap();
    let mut idx = Index::new(d, 0);
    std::fs::write(deps.join("big.rlib"), vec![1u8; 10]).unwrap();
    idx.apply(index::WatchEvent::DirChanged(deps.clone()));
    let mut o = opts(100_000);
    o.walk.excluded.clear();
    o.walk.scope = Some(r.clone());
    assert!(large_files(&idx, &o, &AtomicBool::new(false)).is_empty());
}
