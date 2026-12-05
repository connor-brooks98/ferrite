use index::{Columns, ScanError, ScanOptions, ScanProgress, lookup, path_of, scan};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use tempfile::TempDir;

fn opts(root: &Path) -> ScanOptions {
    ScanOptions {
        root: root.to_path_buf(),
        exclude: Vec::new(),
        one_volume: true,
    }
}

/// Sequential reference: every path under root (not following symlinks), sorted.
fn reference(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    fn walk(p: &Path, out: &mut Vec<PathBuf>) {
        let mut kids: Vec<_> = fs::read_dir(p)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        kids.sort();
        for k in kids {
            out.push(k.clone());
            let md = fs::symlink_metadata(&k).unwrap();
            if md.is_dir() {
                walk(&k, out);
            }
        }
    }
    walk(root, &mut out);
    out.sort();
    out
}

fn build_tree(t: &TempDir) -> PathBuf {
    let r = t.path().join("root");
    for d in ["a/b/c", "a/d", "e"] {
        fs::create_dir_all(r.join(d)).unwrap();
    }
    let mut n = 0;
    for d in ["", "a", "a/b", "a/b/c", "a/d", "e"] {
        for i in 0..8 {
            fs::write(r.join(d).join(format!("f{i}.txt")), vec![b'x'; i + 1]).unwrap();
            n += 1;
        }
    }
    assert_eq!(n, 48);
    r
}

#[test]
fn scan_matches_tree() {
    let t = TempDir::new().unwrap();
    let r = build_tree(&t);
    let p = ScanProgress::default();
    let (d, stats) = scan(&opts(&r), &p).unwrap();
    let mut got: Vec<PathBuf> = (1..d.len()).map(|i| path_of(&d, i)).collect();
    got.sort();
    assert_eq!(got, reference(&r));
    assert_eq!(stats.entries as u32, d.len() - 1);
    assert_eq!(p.entries.load(Ordering::Relaxed) as u32, d.len() - 1);
    // Every id's parent comes before it and subtrees are consistent.
    for i in 1..d.len() {
        let par = d.parent(i).unwrap();
        assert!(par < i);
        assert!(d.subtree(par).contains(&i));
    }
    // Rollup of a/b = files in a/b and a/b/c: 2 × (1+2+…+8) = 72 bytes.
    let ab = lookup(&d, &r.join("a/b")).unwrap();
    assert_eq!(d.rollup_size(ab), 72);
    assert_eq!(d.rollup_size(0), 6 * 36);
}

#[test]
fn scan_skips_excluded_and_symlink_targets() {
    let t = TempDir::new().unwrap();
    let r = build_tree(&t);
    std::os::unix::fs::symlink(r.join("a"), r.join("link-to-a")).unwrap();
    let mut o = opts(&r);
    o.exclude.push(r.join("e"));
    let (d, _) = scan(&o, &ScanProgress::default()).unwrap();
    assert!(
        lookup(&d, &r.join("e")).is_none(),
        "excluded folder must not be indexed"
    );
    let link = lookup(&d, &r.join("link-to-a")).expect("symlink itself is indexed");
    assert_eq!(
        d.subtree(link).len(),
        1,
        "symlink target must not be descended"
    );
}

#[test]
fn scan_counts_denied_dirs() {
    let t = TempDir::new().unwrap();
    let r = build_tree(&t);
    let locked = r.join("locked");
    fs::create_dir(&locked).unwrap();
    fs::write(locked.join("secret"), "x").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let res = scan(&opts(&r), &ScanProgress::default());
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    let (d, stats) = res.unwrap();
    let id = lookup(&d, &locked).expect("the locked folder itself is listed");
    assert_eq!(d.subtree(id).len(), 1);
    assert_eq!(stats.denied, 1);
}

#[test]
fn scan_cancel_returns_error() {
    let t = TempDir::new().unwrap();
    let r = build_tree(&t);
    let p = ScanProgress::default();
    p.cancelled.store(true, Ordering::Relaxed);
    assert!(matches!(scan(&opts(&r), &p), Err(ScanError::Cancelled)));
}

#[test]
fn boot_volume_options_exclude_other_volumes() {
    let o = ScanOptions::for_volume(Path::new("/"));
    assert!(
        !o.one_volume,
        "firmlinked Data folders live on another device"
    );
    for p in ["/System/Volumes", "/Volumes", "/dev", "/private/var/vm"] {
        assert!(o.exclude.iter().any(|e| e == Path::new(p)), "{p}");
    }
    assert!(ScanOptions::for_volume(Path::new("/Volumes/X")).one_volume);
}

#[test]
fn volume_scan_and_watch_skip_temp_folders() {
    let o = index::ScanOptions::for_volume(std::path::Path::new("/"));
    for p in ["/private/var/folders", "/private/tmp"] {
        assert!(
            o.exclude.iter().any(|e| e == std::path::Path::new(p)),
            "{p}"
        );
    }
    // The watcher drops changes under the same folders.
    let ex = o.exclude.clone();
    assert!(index::is_excluded(
        std::path::Path::new("/private/var/folders/xy/T/f"),
        &ex
    ));
    assert!(!index::is_excluded(
        std::path::Path::new("/private/var/db"),
        &ex
    ));
    assert!(!index::is_excluded(
        std::path::Path::new("/Users/me/tmp"),
        &ex
    ));
}
