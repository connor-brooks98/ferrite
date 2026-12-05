use disktools::{
    DupGroup, DupOptions, DupProgress, Found, WalkOptions, default_keep, find_duplicates,
    size_candidates,
};
use index::{Index, IndexData, ScanOptions, ScanProgress, scan};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use tempfile::TempDir;

fn index_of(r: &Path) -> Index<IndexData> {
    let (d, _) = scan(
        &ScanOptions {
            root: r.to_path_buf(),
            exclude: vec![],
            one_volume: true,
        },
        &ScanProgress::default(),
    )
    .unwrap();
    Index::new(d, 0)
}

fn content(len: usize, seed: u8) -> Vec<u8> {
    (0..len).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect()
}

fn dupes(root: &Path, min: u64) -> Vec<DupGroup> {
    let idx = index_of(root);
    let o = DupOptions {
        walk: WalkOptions {
            scope: Some(root.to_path_buf()),
            ..Default::default()
        },
        min_size: min,
    };
    let cancel = AtomicBool::new(false);
    let c = size_candidates(&idx, &o, &cancel);
    find_duplicates(c, &DupProgress::default(), &cancel)
}

fn names(g: &DupGroup) -> Vec<String> {
    g.files.iter().map(|f| f.name.clone()).collect()
}

#[test]
fn finds_identical_files() {
    let t = TempDir::new().unwrap();
    let r = t.path();
    for d in ["a", "b", "c"] {
        fs::create_dir_all(r.join(d)).unwrap();
    }
    let data = content(200_000, 1);
    fs::write(r.join("a/x.bin"), &data).unwrap();
    fs::write(r.join("b/y.bin"), &data).unwrap();
    fs::write(r.join("c/z.bin"), &data).unwrap();
    fs::write(r.join("c/other.bin"), content(200_000, 2)).unwrap();
    fs::write(r.join("small1"), b"tiny").unwrap();
    fs::write(r.join("small2"), b"tiny").unwrap();
    let g = dupes(r, 1000);
    assert_eq!(g.len(), 1);
    assert_eq!(g[0].size, 200_000);
    let mut n = names(&g[0]);
    n.sort();
    assert_eq!(n, ["x.bin", "y.bin", "z.bin"]);
    assert_eq!(dupes(r, 1).len(), 2, "below the minimum they count too");
}

#[test]
fn same_size_different_content() {
    let t = TempDir::new().unwrap();
    let r = t.path();
    let a = content(300_000, 1);
    let mut b = a.clone();
    b[150_000] ^= 0xff; // outside both 64 KB windows
    fs::write(r.join("a.bin"), &a).unwrap();
    fs::write(r.join("b.bin"), &b).unwrap();
    let mut c = a.clone();
    c[10] ^= 1; // inside the first window
    fs::write(r.join("c.bin"), &c).unwrap();
    assert!(dupes(r, 1).is_empty());
}

#[test]
fn hardlinks_are_not_duplicates() {
    let t = TempDir::new().unwrap();
    let r = t.path();
    let data = content(100_000, 3);
    fs::write(r.join("x.bin"), &data).unwrap();
    fs::hard_link(r.join("x.bin"), r.join("y.bin")).unwrap();
    assert!(dupes(r, 1).is_empty(), "two names for one file free nothing");
    fs::write(r.join("z.bin"), &data).unwrap();
    let g = dupes(r, 1);
    assert_eq!(g.len(), 1);
    assert_eq!(g[0].files.len(), 2, "the hard link pair counts once: {:?}", names(&g[0]));
}

#[test]
fn min_size_respected() {
    let t = TempDir::new().unwrap();
    fs::write(t.path().join("a"), b"0123456789").unwrap();
    fs::write(t.path().join("b"), b"0123456789").unwrap();
    assert!(dupes(t.path(), 100).is_empty());
    assert_eq!(dupes(t.path(), 10).len(), 1);
}

#[test]
fn empty_files_are_not_duplicates() {
    let t = TempDir::new().unwrap();
    fs::write(t.path().join("a"), b"").unwrap();
    fs::write(t.path().join("b"), b"").unwrap();
    assert!(dupes(t.path(), 0).is_empty());
}

fn found(path: &str, ctime: u32) -> Found {
    Found {
        path: PathBuf::from(path),
        name: Path::new(path).file_name().unwrap().to_string_lossy().into(),
        kind: fs_core::Kind::Other,
        flags: fs_core::EntryFlags::empty(),
        size: 5,
        alloc: 5,
        mtime: 0,
        ctime,
        added: 0,
    }
}

#[test]
fn default_keep_prefers_oldest_then_shortest() {
    let g = DupGroup {
        size: 5,
        files: vec![
            found("/u/Downloads/copy/a.txt", 100),
            found("/u/Documents/a.txt", 50),
            found("/u/a.txt", 300),
        ],
    };
    assert_eq!(default_keep(&g), 1, "oldest created");
    let g = DupGroup {
        size: 5,
        files: vec![found("/u/x/long/a.txt", 50), found("/u/a.txt", 50)],
    };
    assert_eq!(default_keep(&g), 1, "same age: shortest path");
}

#[test]
fn cancel_stops() {
    let t = TempDir::new().unwrap();
    let data = content(50_000, 9);
    fs::write(t.path().join("a"), &data).unwrap();
    fs::write(t.path().join("b"), &data).unwrap();
    let idx = index_of(t.path());
    let o = DupOptions {
        walk: WalkOptions::default(),
        min_size: 1,
    };
    let c = size_candidates(&idx, &o, &AtomicBool::new(false));
    assert_eq!(c.len(), 1);
    assert!(find_duplicates(c, &DupProgress::default(), &AtomicBool::new(true)).is_empty());
}

#[test]
fn unreadable_file_dropped() {
    let t = TempDir::new().unwrap();
    let r = t.path();
    let data = content(80_000, 4);
    for n in ["a", "b", "c"] {
        fs::write(r.join(n), &data).unwrap();
    }
    fs::set_permissions(r.join("c"), fs::Permissions::from_mode(0o000)).unwrap();
    let g = dupes(r, 1);
    fs::set_permissions(r.join("c"), fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(g.len(), 1);
    assert_eq!(names(&g[0]), ["a", "b"]);
}

#[test]
fn guard_keeps_one_copy_and_requires_kept_copy() {
    use disktools::{guard_copies, item_for_path};
    let t = TempDir::new().unwrap();
    let r = t.path();
    for n in ["a", "b", "c"] {
        fs::write(r.join(n), b"same bytes").unwrap();
    }
    let it = |n: &str| item_for_path(&r.join(n)).unwrap();
    let set = vec![it("a"), it("b"), it("c")];
    // Everything ticked (e.g. the kept copy was also listed elsewhere): the first stays.
    let (go, skipped) = guard_copies(vec![it("a"), it("b"), it("c")], std::slice::from_ref(&set));
    let go: Vec<String> = go.iter().map(|i| i.name.clone()).collect();
    assert_eq!(go, ["b", "c"]);
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].0, r.join("a"));
    // The kept copy vanished before acting: none of its copies go.
    fs::remove_file(r.join("a")).unwrap();
    let (go, skipped) = guard_copies(vec![it("b"), it("c")], std::slice::from_ref(&set));
    assert!(go.is_empty());
    assert_eq!(skipped.len(), 2);
    assert!(skipped[0].1.contains("kept"), "{}", skipped[0].1);
    // Items outside any duplicate set pass through.
    fs::write(r.join("z"), b"z").unwrap();
    let (go, _) = guard_copies(vec![it("z")], std::slice::from_ref(&set));
    assert_eq!(go.len(), 1);
}

/// The index can lag a rewrite (same size, new date): the group carries the date read at hash
/// time, which is what the Trash re-checks against.
#[test]
fn group_dates_come_from_hash_time() {
    let t = TempDir::new().unwrap();
    let r = t.path();
    let data = content(100_000, 4);
    fs::write(r.join("a.bin"), &data).unwrap();
    fs::write(r.join("b.bin"), &data).unwrap();
    let idx = index_of(r);
    let o = DupOptions {
        walk: WalkOptions {
            scope: Some(r.to_path_buf()),
            ..Default::default()
        },
        min_size: 1,
    };
    let cancel = AtomicBool::new(false);
    let c = size_candidates(&idx, &o, &cancel);
    // Rewritten after the scan, with a different modified date.
    fs::write(r.join("b.bin"), &data).unwrap();
    let t2 = libc::timeval {
        tv_sec: 1_600_000_000,
        tv_usec: 0,
    };
    let cs = std::ffi::CString::new(r.join("b.bin").to_str().unwrap()).unwrap();
    // SAFETY: valid path and two timevals.
    assert_eq!(unsafe { libc::utimes(cs.as_ptr(), [t2, t2].as_ptr()) }, 0);
    let g = find_duplicates(c, &DupProgress::default(), &cancel);
    let b = g[0].files.iter().find(|f| f.name == "b.bin").unwrap();
    let m = fs::metadata(r.join("b.bin")).unwrap();
    assert_eq!(b.mtime, index::to_stamp(m.modified().ok()));
}
