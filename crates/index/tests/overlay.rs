use index::{Index, ScanOptions, ScanProgress, VolumeWatcher, WatchEvent, lookup, scan};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tempfile::TempDir;

fn tree(t: &TempDir) -> PathBuf {
    let r = t.path().join("r");
    fs::create_dir_all(r.join("a/sub")).unwrap();
    fs::create_dir_all(r.join("b")).unwrap();
    fs::write(r.join("a/x.txt"), vec![b'x'; 10]).unwrap();
    fs::write(r.join("a/sub/deep.txt"), vec![b'x'; 5]).unwrap();
    fs::write(r.join("b/y.txt"), vec![b'x'; 3]).unwrap();
    r
}

const CREATED: u64 = 1_700_000_000;

fn index_of(r: &Path) -> Index<index::IndexData> {
    let o = ScanOptions {
        root: r.to_path_buf(),
        exclude: vec![],
        one_volume: true,
    };
    let (d, _) = scan(&o, &ScanProgress::default()).unwrap();
    Index::new(d, CREATED)
}

fn names(idx: &Index<index::IndexData>, dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = idx.children(dir).into_iter().map(|e| e.name).collect();
    v.sort();
    v
}

#[test]
fn apply_listing_adds_and_removes() {
    let t = TempDir::new().unwrap();
    let r = tree(&t);
    let mut idx = index_of(&r);
    assert_eq!(names(&idx, &r.join("a")), ["sub", "x.txt"]);
    assert_eq!(idx.rollup_size(&r), Some(18));
    fs::remove_file(r.join("a/x.txt")).unwrap();
    fs::write(r.join("a/new.txt"), vec![b'x'; 100]).unwrap();
    idx.refresh_dir(&r.join("a"));
    assert_eq!(names(&idx, &r.join("a")), ["new.txt", "sub"]);
    // 18 - 10 + 100 all the way up.
    assert_eq!(idx.rollup_size(&r.join("a")), Some(105));
    assert_eq!(idx.rollup_size(&r), Some(108));
    // The base entry for x.txt is no longer live.
    let x = lookup(&idx.base, &r.join("a/x.txt")).unwrap();
    assert!(!idx.is_live(x));
    assert!(idx.is_live(lookup(&idx.base, &r.join("b/y.txt")).unwrap()));
    assert!(idx.overlay_entries().any(|e| e.path == r.join("a/new.txt")));
}

#[test]
fn removed_subfolder_hidden_from_merged_view() {
    let t = TempDir::new().unwrap();
    let r = tree(&t);
    let mut idx = index_of(&r);
    fs::remove_dir_all(r.join("a/sub")).unwrap();
    idx.refresh_dir(&r.join("a"));
    let deep = lookup(&idx.base, &r.join("a/sub/deep.txt")).unwrap();
    assert!(
        !idx.is_live(deep),
        "everything under a deleted folder is gone"
    );
    assert_eq!(idx.rollup_size(&r), Some(13));
}

#[test]
fn new_subfolder_queued_and_scanned() {
    let t = TempDir::new().unwrap();
    let r = tree(&t);
    let mut idx = index_of(&r);
    fs::create_dir_all(r.join("b/fresh/inner")).unwrap();
    fs::write(r.join("b/fresh/inner/z.txt"), vec![b'x'; 7]).unwrap();
    idx.refresh_dir(&r.join("b"));
    assert_eq!(idx.take_pending_scan(), vec![r.join("b/fresh")]);
    idx.rescan_subtree(&r.join("b/fresh"));
    assert!(
        idx.overlay_entries()
            .any(|e| e.path == r.join("b/fresh/inner/z.txt"))
    );
    assert_eq!(idx.rollup_size(&r.join("b")), Some(10));
    assert_eq!(idx.rollup_size(&r), Some(25));
}

#[test]
fn must_scan_subdirs_rescans_subtree() {
    let t = TempDir::new().unwrap();
    let r = tree(&t);
    let mut idx = index_of(&r);
    fs::write(r.join("a/sub/more.txt"), vec![b'x'; 2]).unwrap();
    fs::remove_file(r.join("a/x.txt")).unwrap();
    idx.apply(WatchEvent::MustRescan(r.join("a")));
    assert_eq!(names(&idx, &r.join("a")), ["sub"]);
    assert_eq!(names(&idx, &r.join("a/sub")), ["deep.txt", "more.txt"]);
    assert_eq!(idx.rollup_size(&r.join("a")), Some(7));
}

#[test]
fn compaction_threshold() {
    let t = TempDir::new().unwrap();
    let r = tree(&t);
    let mut idx = index_of(&r);
    assert!(!idx.needs_compaction(CREATED + 3600));
    idx.set_compaction_limit(2);
    fs::write(r.join("b/1"), "").unwrap();
    fs::write(r.join("b/2"), "").unwrap();
    idx.refresh_dir(&r.join("b"));
    assert!(idx.needs_compaction(CREATED + 3600));
    // Older than 7 days also triggers it.
    let idx2 = index_of(&r);
    assert!(idx2.needs_compaction(CREATED + 8 * 24 * 3600));
}

#[test]
#[ignore]
fn live_event_reaches_watcher() {
    let t = TempDir::new().unwrap();
    let r = fs::canonicalize(tree(&t)).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let _w = VolumeWatcher::start(&r, u64::MAX, tx).expect("watcher");
    std::thread::sleep(Duration::from_millis(300));
    fs::write(r.join("b/live.txt"), "x").unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let mut seen = false;
    while std::time::Instant::now() < deadline {
        if let Ok(WatchEvent::DirChanged(p)) = rx.recv_timeout(Duration::from_millis(200))
            && p == r.join("b")
        {
            seen = true;
            break;
        }
    }
    assert!(seen, "no DirChanged for the folder within 3 s");
}

#[test]
fn child_folder_sizes_in_one_pass() {
    use fs_core::EntryFlags;
    let r = |name: &str, dir: bool, size: u64| index::Record {
        name: name.into(),
        flags: if dir {
            EntryFlags::DIR
        } else {
            EntryFlags::empty()
        },
        kind: fs_core::kind_for(
            name,
            if dir {
                EntryFlags::DIR
            } else {
                EntryFlags::empty()
            },
        ),
        size,
        alloc_size: size,
        mtime: None,
        ctime: None,
        added: None,
    };
    let mut b = index::IndexBuilder::new(std::path::PathBuf::from("/r"));
    let a = b.push(0, r("a", true, 0));
    b.push(a, r("f", false, 100));
    let bb = b.push(0, r("b", true, 0));
    let c = b.push(bb, r("c", true, 0));
    b.push(c, r("g", false, 50));
    b.push(0, r("file", false, 7));
    let idx = index::Index::new(b.finish(), 0);
    let m = idx.child_folder_sizes(std::path::Path::new("/r"));
    assert_eq!(m.len(), 2);
    assert_eq!(m["a"], 100);
    assert_eq!(m["b"], 50);
    assert!(
        idx.child_folder_sizes(std::path::Path::new("/nope"))
            .is_empty()
    );
}

#[test]
fn dedupe_events_collapses_repeats() {
    use WatchEvent::*;
    let a = PathBuf::from("/r/a");
    let b = PathBuf::from("/r/b");
    let bc = PathBuf::from("/r/b/c");
    let v = vec![
        DirChanged(a.clone()),
        DirChanged(bc.clone()),
        DirChanged(a.clone()),
        MustRescan(b.clone()),
        DirChanged(bc.clone()),
        HistoryDone,
        HistoryDone,
    ];
    // Repeats go; a folder inside one being rescanned anyway goes; order is kept.
    assert_eq!(
        index::dedupe_events(v),
        vec![DirChanged(a), MustRescan(b), HistoryDone]
    );
}

#[test]
fn size_only_areas_track_sizes_not_listings() {
    let t = TempDir::new().unwrap();
    let r = tree(&t); // a/x.txt 10, a/sub/deep.txt 5, b/y.txt 3
    let mut idx = index_of(&r);
    idx.set_size_only_areas(vec![r.join("a")]);
    // A busy cache-like folder: files come and go.
    fs::write(r.join("a/c1"), vec![b'x'; 100]).unwrap();
    fs::write(r.join("a/c2"), vec![b'x'; 50]).unwrap();
    fs::remove_file(r.join("a/x.txt")).unwrap();
    idx.apply(WatchEvent::DirChanged(r.join("a")));
    assert_eq!(idx.rollup_size(&r.join("a")), Some(155)); // 100 + 50 + 5
    assert_eq!(idx.rollup_size(&r), Some(158));
    assert_eq!(
        idx.overlay_len(),
        0,
        "no listings kept for size-only folders"
    );
    // A second change is measured against the last one, not the base.
    fs::remove_file(r.join("a/c2")).unwrap();
    idx.apply(WatchEvent::DirChanged(r.join("a")));
    assert_eq!(idx.rollup_size(&r), Some(108));
    // A new folder inside is scanned for its size; a removed one takes its size away.
    fs::create_dir(r.join("a/new")).unwrap();
    fs::write(r.join("a/new/n"), vec![b'x'; 7]).unwrap();
    idx.apply(WatchEvent::DirChanged(r.join("a")));
    assert_eq!(idx.rollup_size(&r.join("a")), Some(112));
    fs::remove_dir_all(r.join("a/sub")).unwrap();
    idx.apply(WatchEvent::DirChanged(r.join("a")));
    assert_eq!(idx.rollup_size(&r.join("a")), Some(107));
    assert_eq!(idx.overlay_len(), 0);
    // Outside the size-only areas, listings are kept as before.
    fs::write(r.join("b/z.txt"), vec![b'x'; 1]).unwrap();
    idx.apply(WatchEvent::DirChanged(r.join("b")));
    assert_eq!(names(&idx, &r.join("b")), ["y.txt", "z.txt"]);
}

#[test]
fn excluded_folders_are_not_scanned_when_they_appear() {
    let t = TempDir::new().unwrap();
    let r = tree(&t);
    let mut idx = index_of(&r);
    idx.set_excluded(vec![r.join("skip")]);
    fs::create_dir(r.join("skip")).unwrap();
    fs::write(r.join("skip/f"), vec![b'x'; 9]).unwrap();
    idx.apply(WatchEvent::DirChanged(r.clone()));
    assert!(idx.children(&r.join("skip")).is_empty());
    assert_eq!(
        idx.rollup_size(&r),
        Some(18),
        "excluded contents don't count"
    );
}

#[test]
fn parent_refresh_keeps_subfolder_size() {
    let t = TempDir::new().unwrap();
    let r = tree(&t);
    let mut idx = index_of(&r);
    assert_eq!(idx.rollup_size(&r.join("a")), Some(15));
    fs::write(r.join("top.txt"), vec![b'x'; 1]).unwrap();
    idx.refresh_dir(&r);
    assert_eq!(idx.rollup_size(&r.join("a")), Some(15));
}
