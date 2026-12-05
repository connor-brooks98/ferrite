use disktools::{
    CleanupHistory, FolderTrash, Item, SystemTrash, Trashed, empty_trash, item_for_path,
    move_to_trash, private_size, trash_usage,
};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

fn setup() -> (TempDir, PathBuf, PathBuf) {
    let t = TempDir::new().unwrap();
    let work = t.path().join("work");
    let trash = t.path().join("Trash");
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&trash).unwrap();
    (t, work, trash)
}

fn file(dir: &Path, name: &str, len: usize) -> Item {
    let p = dir.join(name);
    fs::write(&p, vec![7u8; len]).unwrap();
    item_for_path(&p).unwrap()
}

#[test]
fn trash_and_put_back_roundtrip() {
    let (_t, work, trash) = setup();
    let a = file(&work, "a.bin", 100);
    fs::create_dir_all(work.join("Pkg.app/Contents")).unwrap();
    fs::write(work.join("Pkg.app/Contents/x"), b"x").unwrap();
    let pkg = item_for_path(&work.join("Pkg.app")).unwrap();
    let out = move_to_trash(&[a.clone(), pkg], &FolderTrash(trash.clone()));
    assert_eq!(out.trashed.len(), 2, "skipped: {:?}", out.skipped);
    assert!(!work.join("a.bin").exists() && !work.join("Pkg.app").exists());
    assert!(trash.join("a.bin").exists() && trash.join("Pkg.app/Contents/x").exists());
    let mut h = CleanupHistory::default();
    h.record("Large Files", out.trashed);
    assert_eq!(h.len(), 2);
    let back = h.put_back_last();
    assert!(back.failed.is_empty(), "{:?}", back.failed);
    assert_eq!(back.restored.len(), 2);
    assert!(work.join("a.bin").exists() && work.join("Pkg.app/Contents/x").exists());
    assert_eq!(h.len(), 0);
}

#[test]
fn trash_skips_changed_and_missing() {
    let (_t, work, trash) = setup();
    let gone = file(&work, "gone.bin", 10);
    let grown = file(&work, "grown.bin", 10);
    let replaced = file(&work, "replaced.bin", 10);
    let fine = file(&work, "fine.bin", 10);
    fs::remove_file(work.join("gone.bin")).unwrap();
    fs::write(work.join("grown.bin"), vec![1u8; 20]).unwrap();
    // Same size, but a different (older) modified date: someone replaced it.
    fs::write(work.join("replaced.bin"), vec![1u8; 10]).unwrap();
    let old = libc::timeval {
        tv_sec: 1_000_000_000,
        tv_usec: 0,
    };
    let c = std::ffi::CString::new(work.join("replaced.bin").to_str().unwrap()).unwrap();
    // SAFETY: valid path and two timevals.
    assert_eq!(unsafe { libc::utimes(c.as_ptr(), [old, old].as_ptr()) }, 0);
    let out = move_to_trash(
        &[gone, grown, replaced, fine],
        &FolderTrash(trash.clone()),
    );
    let trashed: Vec<&Path> = out.trashed.iter().map(|t| t.original.as_path()).collect();
    assert_eq!(trashed, [work.join("fine.bin")]);
    assert_eq!(out.skipped.len(), 3);
    assert!(work.join("grown.bin").exists() && work.join("replaced.bin").exists());
    let reasons: Vec<&str> = out.skipped.iter().map(|s| s.1.as_str()).collect();
    assert!(reasons[0].contains("no longer there"), "{reasons:?}");
    assert!(reasons[1].contains("changed"), "{reasons:?}");
}

#[test]
fn put_back_onto_taken_name_keeps_both() {
    let (_t, work, trash) = setup();
    let a = file(&work, "a.txt", 5);
    let out = move_to_trash(&[a], &FolderTrash(trash));
    fs::write(work.join("a.txt"), b"new").unwrap();
    let mut h = CleanupHistory::default();
    h.record("x", out.trashed);
    let back = h.put_back_last();
    assert!(back.failed.is_empty());
    assert_eq!(fs::read(work.join("a.txt")).unwrap(), b"new");
    assert_eq!(fs::read(work.join("a 2.txt")).unwrap(), vec![7u8; 5]);
}

fn fake(n: usize, tag: &str) -> Vec<Trashed> {
    (0..n)
        .map(|i| Trashed {
            original: PathBuf::from(format!("/o/{tag}{i}")),
            in_trash: PathBuf::from(format!("/t/{tag}{i}")),
            bytes: 1,
        })
        .collect()
}

#[test]
fn history_caps_at_500_items() {
    let mut h = CleanupHistory::default();
    h.record("one", fake(300, "a"));
    h.record("two", fake(300, "b"));
    assert_eq!(h.len(), 500);
    h.record("three", fake(600, "c"));
    assert_eq!(h.len(), 500, "a batch over the cap keeps its newest 500");
    h.forget_under(Path::new("/t"));
    assert_eq!(h.len(), 0);
}

#[test]
fn history_persists_json() {
    let t = TempDir::new().unwrap();
    let p = t.path().join("sub/history.json");
    let mut h = CleanupHistory::default();
    h.record("Duplicates", fake(3, "d"));
    h.save(&p).unwrap();
    let back = CleanupHistory::load(&p);
    assert_eq!(back.len(), 3);
    assert_eq!(back.last_label(), Some("Duplicates"));
    // Missing or unreadable files give an empty history (the window must still open).
    fs::write(&p, b"{not json").unwrap();
    assert_eq!(CleanupHistory::load(&p).len(), 0);
}

#[test]
fn empty_trash_only_given_dirs() {
    let t = TempDir::new().unwrap();
    let trash = t.path().join("Trash");
    let sibling = t.path().join("Keep");
    fs::create_dir_all(trash.join("folder/inner")).unwrap();
    fs::write(trash.join("folder/inner/x"), vec![1u8; 50_000]).unwrap();
    fs::write(trash.join("y"), vec![1u8; 10_000]).unwrap();
    fs::create_dir_all(&sibling).unwrap();
    fs::write(sibling.join("z"), b"keep me").unwrap();
    let (n, bytes) = trash_usage(std::slice::from_ref(&trash));
    assert_eq!(n, 2);
    assert!(bytes >= 60_000);
    let out = empty_trash(std::slice::from_ref(&trash));
    assert!(out.failed.is_empty(), "{:?}", out.failed);
    assert_eq!(out.removed, 2);
    assert!(out.freed >= 60_000);
    assert!(trash.is_dir(), "the Trash folder itself stays");
    assert_eq!(fs::read_dir(&trash).unwrap().count(), 0);
    assert_eq!(fs::read(sibling.join("z")).unwrap(), b"keep me");
}

#[test]
fn private_size_counts_unshared_bytes() {
    let t = TempDir::new().unwrap();
    let a = t.path().join("a.bin");
    fs::write(&a, vec![3u8; 1_000_000]).unwrap();
    let Some(sz) = private_size(&a) else {
        eprintln!("private size unsupported here (not APFS); skipping");
        return;
    };
    assert!(sz >= 1_000_000, "{sz}");
    let b = t.path().join("b.bin");
    let ok = std::process::Command::new("cp")
        .args(["-c", a.to_str().unwrap(), b.to_str().unwrap()])
        .status()
        .unwrap()
        .success();
    if ok {
        assert_eq!(private_size(&b), Some(0), "a clone shares every block");
    }
    assert_eq!(private_size(t.path()), None, "folders have no private size");
}

/// Uses the real Trash (~/.Trash) with a temp file and puts it straight back.
/// Run by hand: `cargo test -p disktools --test trash -- --ignored`.
#[test]
#[ignore]
fn system_trash_roundtrip() {
    let t = TempDir::new().unwrap();
    let a = file(t.path(), "ferrite-m3-trash-test.bin", 10);
    let out = move_to_trash(std::slice::from_ref(&a), &SystemTrash);
    assert_eq!(out.trashed.len(), 1, "{:?}", out.skipped);
    assert!(!a.path.exists());
    let mut h = CleanupHistory::default();
    h.record("test", out.trashed);
    let back = h.put_back_last();
    assert!(back.failed.is_empty(), "{:?}", back.failed);
    assert!(a.path.exists());
}

/// Scan, a rebuild touches a `target/` folder, then the listed files trash cleanly (the
/// hand-check saw "it changed since the scan" for every rebuilt .rlib).
#[test]
fn trash_from_a_scan_of_a_rebuilt_target_folder() {
    use disktools::{LargeOptions, WalkOptions, large_files};
    use index::{Index, ScanOptions, ScanProgress, scan};
    let (t, _work, trash) = setup();
    let r = t.path().join("r");
    let deps = r.join("proj/target/release/deps");
    fs::create_dir_all(&deps).unwrap();
    fs::write(deps.join("kept.rlib"), vec![1u8; 2000]).unwrap();
    fs::write(deps.join("rebuilt.rlib"), vec![1u8; 2000]).unwrap();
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
    fs::write(deps.join("rebuilt.rlib"), vec![2u8; 3000]).unwrap();
    fs::write(deps.join("fresh.rmeta"), vec![2u8; 1500]).unwrap();
    idx.apply(index::WatchEvent::DirChanged(deps.clone()));
    let o = LargeOptions {
        walk: WalkOptions {
            scope: Some(r.clone()),
            excluded: vec![],
            include_hidden: true,
            ..Default::default()
        },
        min_bytes: 1,
        limit: 100,
        ..Default::default()
    };
    let found = large_files(&idx, &o, &std::sync::atomic::AtomicBool::new(false));
    assert_eq!(found.len(), 3, "{found:?}");
    let items: Vec<Item> = found
        .iter()
        .map(|f| Item {
            path: f.path.clone(),
            name: f.name.clone(),
            kind: f.kind,
            flags: f.flags,
            bytes: f.alloc,
            size: f.size,
            mtime: f.mtime,
            ..Default::default()
        })
        .collect();
    let out = move_to_trash(&items, &FolderTrash(trash.clone()));
    assert!(out.skipped.is_empty(), "skipped: {:?}", out.skipped);
    assert_eq!(out.trashed.len(), 3);
    assert_eq!(fs::read_dir(&deps).unwrap().count(), 0);
}

/// A minimal `.DS_Store` in Finder's layout (one leaf node) holding `records`
/// (file name, code, string value).
fn ds_store(records: &[(&str, &str, &str)]) -> Vec<u8> {
    fn utf16(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(|u| u.to_be_bytes()).collect()
    }
    let mut leaf = Vec::new();
    leaf.extend(0u32.to_be_bytes()); // no children
    leaf.extend((records.len() as u32).to_be_bytes());
    for (file, code, value) in records {
        leaf.extend((file.encode_utf16().count() as u32).to_be_bytes());
        leaf.extend(utf16(file));
        leaf.extend(code.as_bytes());
        leaf.extend(b"ustr");
        leaf.extend((value.encode_utf16().count() as u32).to_be_bytes());
        leaf.extend(utf16(value));
    }
    // Blocks (offsets from byte 4): header 0..32, DSDB 32..64, leaf at 64 (rounded to 2^k),
    // root block after it.
    let leaf_size = leaf.len().next_power_of_two().max(32);
    let leaf_at = 64usize;
    let root_at = leaf_at + leaf_size;
    let mut root = Vec::new();
    root.extend(2u32.to_be_bytes());
    root.extend(0u32.to_be_bytes());
    let mut offsets = [0u32; 256];
    offsets[0] = 32 | 5;
    offsets[1] = leaf_at as u32 | leaf_size.trailing_zeros();
    for o in offsets {
        root.extend(o.to_be_bytes());
    }
    root.extend(1u32.to_be_bytes());
    root.push(4);
    root.extend(b"DSDB");
    root.extend(0u32.to_be_bytes());
    let mut d = vec![0u8; root_at + root.len()];
    d[0..4].copy_from_slice(b"Bud1");
    d[4..8].copy_from_slice(&(root_at as u32).to_be_bytes());
    d[8..12].copy_from_slice(&(root.len() as u32).to_be_bytes());
    d[32..36].copy_from_slice(&1u32.to_be_bytes()); // DSDB: top node = block 1
    d[leaf_at..leaf_at + leaf.len()].copy_from_slice(&leaf);
    d[root_at..].copy_from_slice(&root);
    let mut file = vec![0, 0, 0, 1];
    file.extend(d);
    file
}

#[test]
fn finder_put_back_records_are_read() {
    let t = TempDir::new().unwrap();
    let ds = t.path().join(".DS_Store");
    fs::write(
        &ds,
        ds_store(&[
            ("Lecture.pdf", "ptbL", "Users/me/Downloads/"),
            ("Lecture.pdf", "ptbN", "Lecture.pdf"),
            ("notes 2.txt", "ptbL", "Users/me/Documents/Notes/"),
            ("notes 2.txt", "ptbN", "notes.txt"),
            ("only-name.txt", "ptbN", "only-name.txt"),
            ("escape.txt", "ptbL", "../../etc/"),
            ("escape.txt", "ptbN", "passwd"),
        ]),
    )
    .unwrap();
    let m = disktools::finder_put_back_records(&ds, Path::new("/"));
    assert_eq!(m.get("Lecture.pdf").unwrap(), Path::new("/Users/me/Downloads/Lecture.pdf"));
    assert_eq!(m.get("notes 2.txt").unwrap(), Path::new("/Users/me/Documents/Notes/notes.txt"));
    assert!(!m.contains_key("only-name.txt"), "a name without a folder isn't a record");
    assert!(!m.contains_key("escape.txt"), "never climbs out of the volume");
    // Garbage and missing files give nothing (never a panic).
    fs::write(&ds, b"\0\0\0\x01Bud1garbage").unwrap();
    assert!(disktools::finder_put_back_records(&ds, Path::new("/")).is_empty());
    assert!(disktools::finder_put_back_records(&t.path().join("none"), Path::new("/")).is_empty());
}

#[test]
fn put_back_from_history_or_finder_record_only() {
    let (t, work, trash) = setup();
    // Trashed by a Ferrite cleanup: the history knows where it came from.
    let a = file(&work, "a.pdf", 10);
    let out = move_to_trash(&[a], &FolderTrash(trash.clone()));
    let mut h = CleanupHistory::default();
    h.record("Duplicates", out.trashed);
    let in_trash = trash.join("a.pdf");
    assert_eq!(disktools::put_back_target(&in_trash, &h).unwrap(), work.join("a.pdf"));
    // Trashed by Finder: its record (relative to the volume root "/").
    fs::write(trash.join("b.txt"), b"b").unwrap();
    let orig_b = t.path().join("gone-folder/b.txt");
    let rel = orig_b.parent().unwrap().strip_prefix("/").unwrap().to_str().unwrap().to_string();
    fs::write(
        trash.join(".DS_Store"),
        ds_store(&[("b.txt", "ptbL", &format!("{rel}/")), ("b.txt", "ptbN", "b.txt")]),
    )
    .unwrap();
    assert_eq!(disktools::put_back_target(&trash.join("b.txt"), &h).unwrap(), orig_b);
    // Neither knows: no guess.
    fs::write(trash.join("c.txt"), b"c").unwrap();
    assert_eq!(disktools::put_back_target(&trash.join("c.txt"), &h), None);
    // Putting back remakes a missing folder and never overwrites.
    let to = disktools::put_back_item(&trash.join("b.txt"), &orig_b).unwrap();
    assert_eq!(to, orig_b);
    assert_eq!(fs::read(&orig_b).unwrap(), b"b");
    fs::write(work.join("a.pdf"), b"new").unwrap();
    let to = disktools::put_back_item(&in_trash, &work.join("a.pdf")).unwrap();
    assert_eq!(to, work.join("a 2.pdf"));
    assert_eq!(fs::read(work.join("a.pdf")).unwrap(), b"new");
    h.forget(&in_trash);
    assert!(h.is_empty());
}

#[test]
fn trash_dirs_include_icloud_drive_trash() {
    let t = TempDir::new().unwrap();
    let home = t.path();
    // (Only real folders owned by the user count as Trash roots.)
    fs::create_dir_all(home.join(".Trash")).unwrap();
    let me = uid();
    assert_eq!(disktools::trash_dirs(home, me)[0], home.join(".Trash"));
    assert!(!disktools::trash_dirs(home, me).contains(&home.join("Library/Mobile Documents/.Trash")));
    fs::create_dir_all(home.join("Library/Mobile Documents/.Trash")).unwrap();
    assert!(disktools::trash_dirs(home, me).contains(&home.join("Library/Mobile Documents/.Trash")));
}

/// Reads a real `.DS_Store` read-only (run by hand:
/// `FERRITE_DS_STORE=~/.Trash/.DS_Store cargo test -p disktools --test trash -- --ignored real_ds`).
#[test]
#[ignore]
fn real_ds_store_parses() {
    let Some(p) = std::env::var_os("FERRITE_DS_STORE") else { return };
    let m = disktools::finder_put_back_records(Path::new(&p), Path::new("/"));
    println!("{} put-back records", m.len());
    assert!(!m.is_empty());
}

// ---- Trash roots are never symlinks, and are owned by the user (temp dirs only) ----

fn uid() -> u32 {
    // SAFETY: getuid has no preconditions.
    unsafe { libc::getuid() }
}

/// A "victim" folder outside every Trash, with a file that must survive.
fn victim(t: &Path) -> PathBuf {
    let v = t.join("victim-home");
    fs::create_dir_all(&v).unwrap();
    fs::write(v.join("precious.txt"), b"keep me").unwrap();
    v
}

#[test]
fn symlinked_home_trash_is_refused_and_never_emptied() {
    let t = TempDir::new().unwrap();
    let home = t.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let v = victim(t.path());
    std::os::unix::fs::symlink(&v, home.join(".Trash")).unwrap();
    let vols = t.path().join("Volumes");
    fs::create_dir_all(&vols).unwrap();
    let dirs = disktools::trash_dirs_in(&home, uid(), &vols);
    assert!(dirs.is_empty(), "{dirs:?}");
    // Even if a caller passes it, emptying refuses a symlinked root.
    let out = empty_trash(&[home.join(".Trash")]);
    assert_eq!(out.removed, 0);
    assert_eq!(out.failed.len(), 1, "{:?}", out.failed);
    assert_eq!(fs::read(v.join("precious.txt")).unwrap(), b"keep me");
    assert_eq!(trash_usage(&[home.join(".Trash")]).0, 0, "a symlinked root is not even counted");
}

#[test]
fn volume_trash_roots_must_be_real_user_owned_folders() {
    let t = TempDir::new().unwrap();
    let home = t.path().join("home");
    fs::create_dir_all(home.join(".Trash")).unwrap();
    let vols = t.path().join("Volumes");
    let v = victim(t.path());
    let me = uid().to_string();
    // A: .Trashes/<uid> -> victim (the crafted-USB-stick case).
    fs::create_dir_all(vols.join("A/.Trashes")).unwrap();
    std::os::unix::fs::symlink(&v, vols.join("A/.Trashes").join(&me)).unwrap();
    // B: .Trashes itself -> a folder holding <uid>.
    let elsewhere = t.path().join("elsewhere");
    fs::create_dir_all(elsewhere.join(&me)).unwrap();
    fs::create_dir_all(vols.join("B")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, vols.join("B/.Trashes")).unwrap();
    // C: a real one.
    fs::create_dir_all(vols.join("C/.Trashes").join(&me)).unwrap();
    // D: the volume itself is a symlink (like /Volumes/Macintosh HD -> /).
    std::os::unix::fs::symlink(vols.join("C"), vols.join("D")).unwrap();
    let dirs = disktools::trash_dirs_in(&home, uid(), &vols);
    assert_eq!(dirs, vec![home.join(".Trash"), vols.join("C/.Trashes").join(&me)]);
    // Owned by someone else: a folder named for another uid (it's ours, so the owner differs).
    let other = uid() + 1;
    fs::create_dir_all(home.join("h2")).unwrap();
    fs::create_dir_all(vols.join("C/.Trashes").join(other.to_string())).unwrap();
    assert!(disktools::trash_dirs_in(&home.join("h2"), other, &vols).is_empty());
    let _ = empty_trash(&dirs);
    assert_eq!(fs::read(v.join("precious.txt")).unwrap(), b"keep me");
}

#[test]
fn symlinked_icloud_trash_is_refused() {
    let t = TempDir::new().unwrap();
    let home = t.path().join("home");
    fs::create_dir_all(home.join(".Trash")).unwrap();
    fs::create_dir_all(home.join("Library")).unwrap();
    let v = victim(t.path());
    fs::create_dir_all(v.join(".Trash")).unwrap();
    std::os::unix::fs::symlink(&v, home.join("Library/Mobile Documents")).unwrap();
    let vols = t.path().join("Volumes");
    fs::create_dir_all(&vols).unwrap();
    assert_eq!(disktools::trash_dirs_in(&home, uid(), &vols), vec![home.join(".Trash")]);
}

#[test]
fn emptying_does_not_follow_links_inside_the_trash() {
    let t = TempDir::new().unwrap();
    let trash = t.path().join("Trash");
    fs::create_dir_all(&trash).unwrap();
    let v = victim(t.path());
    std::os::unix::fs::symlink(&v, trash.join("link-to-victim")).unwrap();
    let out = empty_trash(std::slice::from_ref(&trash));
    assert!(out.failed.is_empty(), "{:?}", out.failed);
    assert!(fs::symlink_metadata(trash.join("link-to-victim")).is_err(), "the link itself goes");
    assert_eq!(fs::read(v.join("precious.txt")).unwrap(), b"keep me");
}

#[test]
fn symlinked_child_directories_are_unlinked_and_their_targets_untouched() {
    let t = TempDir::new().unwrap();
    let trash = t.path().join("Trash");
    let v = victim(t.path());
    fs::create_dir_all(trash.join("folder/deeper")).unwrap();
    fs::write(trash.join("folder/deeper/a.txt"), b"junk").unwrap();
    std::os::unix::fs::symlink(&v, trash.join("folder/link-to-victim")).unwrap();
    std::os::unix::fs::symlink(&v, trash.join("folder/deeper/link-again")).unwrap();
    std::os::unix::fs::symlink(&v, trash.join("top-link")).unwrap();
    let out = empty_trash(std::slice::from_ref(&trash));
    assert!(out.failed.is_empty(), "{:?}", out.failed);
    assert_eq!(out.removed, 2);
    assert_eq!(fs::read_dir(&trash).unwrap().count(), 0, "everything inside is gone");
    assert!(trash.is_dir(), "the Trash folder itself stays");
    assert_eq!(fs::read(v.join("precious.txt")).unwrap(), b"keep me");
    assert_eq!(fs::read_dir(&v).unwrap().count(), 1, "the target folder is untouched");
}

#[test]
fn a_root_owned_by_someone_else_is_not_emptied() {
    // A root-owned folder can't be made here without privileges; /private/var/root is
    // root's and unreadable, so emptying it must fail without touching anything.
    let out = empty_trash(&[PathBuf::from("/private/var/root")]);
    assert_eq!(out.removed, 0);
    assert_eq!(out.failed.len(), 1, "{:?}", out.failed);
}

#[test]
fn a_failure_inside_an_item_keeps_going_and_counts_what_was_freed() {
    use std::os::unix::fs::PermissionsExt;
    let t = TempDir::new().unwrap();
    let trash = t.path().join("Trash");
    let item = trash.join("project");
    let locked = item.join("locked");
    fs::create_dir_all(&locked).unwrap();
    fs::write(locked.join("stuck.bin"), vec![1u8; 20_000]).unwrap();
    fs::write(item.join("loose.bin"), vec![1u8; 200_000]).unwrap();
    fs::write(trash.join("other.bin"), vec![1u8; 50_000]).unwrap();
    // Entries in a read-only folder can't be removed.
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
    let out = empty_trash(std::slice::from_ref(&trash));
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(out.failed.len(), 1, "{:?}", out.failed);
    assert!(out.failed[0].0.ends_with("project"));
    assert!(!item.join("loose.bin").exists(), "the sibling after the failure was still removed");
    assert!(locked.join("stuck.bin").exists());
    assert!(!trash.join("other.bin").exists());
    assert_eq!(out.removed, 1);
    assert!(out.freed >= 250_000, "bytes freed inside the failed item count too: {}", out.freed);
}
