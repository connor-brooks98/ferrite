use fs_core::{
    ConflictChoice, DropOp, FsError, Modifiers, copy_item, duplicate, link_item, move_item,
    new_folder, plan_drop, rename_item, trash_item, unique_name, untitled_folder_name,
    validate_name,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

const NONE: Modifiers = Modifiers {
    option: false,
    command: false,
};

fn write(p: &Path, s: &str) {
    fs::write(p, s).unwrap();
}
fn read(p: &Path) -> String {
    fs::read_to_string(p).unwrap()
}
fn never(_: &Path) -> ConflictChoice {
    panic!("conflict callback should not be called")
}

// ---------- names ----------

#[test]
fn unique_name_file() {
    let t = TempDir::new().unwrap();
    assert_eq!(unique_name(t.path(), "a.txt"), "a.txt");
    write(&t.path().join("a.txt"), "");
    assert_eq!(unique_name(t.path(), "a.txt"), "a 2.txt");
    write(&t.path().join("a 2.txt"), "");
    assert_eq!(unique_name(t.path(), "a.txt"), "a 3.txt");
    // A name that already ends in a number continues from it.
    assert_eq!(unique_name(t.path(), "a 2.txt"), "a 3.txt");
}

#[test]
fn unique_name_folder_and_package() {
    let t = TempDir::new().unwrap();
    fs::create_dir(t.path().join("my.folder")).unwrap();
    assert_eq!(unique_name(t.path(), "my.folder"), "my.folder 2");
    fs::create_dir(t.path().join("x")).unwrap();
    assert_eq!(unique_name(t.path(), "x"), "x 2");
    fs::create_dir(t.path().join("Foo.app")).unwrap();
    assert_eq!(unique_name(t.path(), "Foo.app"), "Foo 2.app");
}

#[test]
fn untitled_folder_sequence() {
    let t = TempDir::new().unwrap();
    assert_eq!(untitled_folder_name(t.path()), "untitled folder");
    fs::create_dir(t.path().join("untitled folder")).unwrap();
    assert_eq!(untitled_folder_name(t.path()), "untitled folder 2");
    let p = new_folder(t.path()).unwrap();
    assert_eq!(p, t.path().join("untitled folder 2"));
    assert!(p.is_dir());
}

#[test]
fn rename_validates_names() {
    for bad in ["", "a/b", ".", "..", &"x".repeat(256)] {
        assert!(
            matches!(validate_name(bad), Err(FsError::InvalidName(_))),
            "{bad:?} should be rejected"
        );
    }
    for good in ["a:b", "\u{1F680}", ".hidden", &"x".repeat(255)] {
        assert!(validate_name(good).is_ok(), "{good:?} should be accepted");
    }
    let t = TempDir::new().unwrap();
    write(&t.path().join("f"), "1");
    assert!(matches!(
        rename_item(&t.path().join("f"), "a/b"),
        Err(FsError::InvalidName(_))
    ));
    let p = rename_item(&t.path().join("f"), "\u{1F680}.txt").unwrap();
    assert_eq!(read(&p), "1");
}

#[test]
fn rename_case_only_allowed() {
    let t = TempDir::new().unwrap();
    write(&t.path().join("a.txt"), "1");
    let p = rename_item(&t.path().join("a.txt"), "A.txt").unwrap();
    assert_eq!(p, t.path().join("A.txt"));
    let names: Vec<_> = fs::read_dir(t.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, vec![std::ffi::OsString::from("A.txt")]);
}

#[test]
fn rename_conflict_errors() {
    let t = TempDir::new().unwrap();
    write(&t.path().join("a"), "1");
    write(&t.path().join("b"), "2");
    assert!(matches!(
        rename_item(&t.path().join("a"), "b"),
        Err(FsError::Conflict(_))
    ));
    assert_eq!(read(&t.path().join("b")), "2");
}

// ---------- plan_drop ----------

#[test]
fn plan_drop_same_volume_moves() {
    let t = TempDir::new().unwrap();
    write(&t.path().join("f"), "");
    fs::create_dir(t.path().join("d")).unwrap();
    assert_eq!(
        plan_drop(&t.path().join("f"), &t.path().join("d"), NONE).unwrap(),
        DropOp::Move
    );
}

#[test]
fn plan_drop_modifiers() {
    let t = TempDir::new().unwrap();
    write(&t.path().join("f"), "");
    let (f, d) = (t.path().join("f"), t.path().to_path_buf());
    let m = |option, command| Modifiers { option, command };
    assert_eq!(plan_drop(&f, &d, m(true, false)).unwrap(), DropOp::Copy);
    assert_eq!(plan_drop(&f, &d, m(false, true)).unwrap(), DropOp::Move);
    assert_eq!(plan_drop(&f, &d, m(true, true)).unwrap(), DropOp::Link);
}

#[test]
fn plan_drop_other_volume_copies() {
    // /dev is devfs, a different device from the temp dir.
    let t = TempDir::new().unwrap();
    write(&t.path().join("f"), "");
    assert_eq!(
        plan_drop(&t.path().join("f"), Path::new("/dev"), NONE).unwrap(),
        DropOp::Copy
    );
}

#[test]
fn refuses_move_into_descendant() {
    let t = TempDir::new().unwrap();
    let a = t.path().join("a");
    fs::create_dir_all(a.join("b")).unwrap();
    assert!(matches!(
        plan_drop(&a, &a.join("b"), NONE),
        Err(FsError::IntoItself)
    ));
    assert!(matches!(plan_drop(&a, &a, NONE), Err(FsError::IntoItself)));
    // A sibling whose name merely starts with "a" is fine.
    fs::create_dir(t.path().join("ab")).unwrap();
    assert!(plan_drop(&a, &t.path().join("ab"), NONE).is_ok());
    let mut called = false;
    let r = move_item(&a, &a.join("b"), &mut |_| {
        called = true;
        ConflictChoice::Skip
    });
    assert!(matches!(r, Err(FsError::IntoItself)));
    assert!(!called);
}

// ---------- copy / move / link ----------

fn two_dirs() -> (TempDir, PathBuf, PathBuf) {
    let t = TempDir::new().unwrap();
    let (s, d) = (t.path().join("src"), t.path().join("dst"));
    fs::create_dir(&s).unwrap();
    fs::create_dir(&d).unwrap();
    (t, s, d)
}

#[test]
fn copy_no_conflict() {
    let (_t, s, d) = two_dirs();
    write(&s.join("f.txt"), "hi");
    let out = copy_item(&s.join("f.txt"), &d, &mut never)
        .unwrap()
        .unwrap();
    assert_eq!(out, d.join("f.txt"));
    assert_eq!(read(&out), "hi");
    assert!(s.join("f.txt").exists());
}

#[test]
fn copy_conflict_keep_both_appends_2() {
    let (_t, s, d) = two_dirs();
    write(&s.join("f.txt"), "new");
    write(&d.join("f.txt"), "old");
    let mut seen = None;
    let out = copy_item(&s.join("f.txt"), &d, &mut |p| {
        seen = Some(p.to_path_buf());
        ConflictChoice::KeepBoth
    })
    .unwrap()
    .unwrap();
    assert_eq!(seen, Some(d.join("f.txt")));
    assert_eq!(out, d.join("f 2.txt"));
    assert_eq!(read(&out), "new");
    assert_eq!(read(&d.join("f.txt")), "old");
}

#[test]
fn copy_conflict_replace_trashes_existing_only_when_chosen() {
    let trash = stand_in_trash();
    let (_t, s, d) = two_dirs();
    let marker = format!("ferrite-test-{}.txt", std::process::id());
    write(&s.join(&marker), "new");
    write(&d.join(&marker), "old");
    let out = copy_item(&s.join(&marker), &d, &mut |_| ConflictChoice::Replace)
        .unwrap()
        .unwrap();
    assert_eq!(out, d.join(&marker));
    assert_eq!(read(&out), "new");
    // The replaced file went to the Trash, not into oblivion.
    let trashed: Vec<_> = fs::read_dir(trash)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(marker.trim_end_matches(".txt"))
        })
        .collect();
    assert!(!trashed.is_empty(), "replaced item not found in Trash");
    for e in trashed {
        let _ = fs::remove_file(e.path());
    }
}

#[test]
fn copy_conflict_skip_returns_none() {
    let (_t, s, d) = two_dirs();
    write(&s.join("f"), "new");
    write(&d.join("f"), "old");
    assert!(
        copy_item(&s.join("f"), &d, &mut |_| ConflictChoice::Skip)
            .unwrap()
            .is_none()
    );
    assert_eq!(read(&d.join("f")), "old");
}

#[test]
fn move_conflict_skip_leaves_both() {
    let (_t, s, d) = two_dirs();
    write(&s.join("f"), "new");
    write(&d.join("f"), "old");
    assert!(
        move_item(&s.join("f"), &d, &mut |_| ConflictChoice::Skip)
            .unwrap()
            .is_none()
    );
    assert_eq!(read(&s.join("f")), "new");
    assert_eq!(read(&d.join("f")), "old");
}

#[test]
fn move_same_volume() {
    let (_t, s, d) = two_dirs();
    write(&s.join("f"), "x");
    let out = move_item(&s.join("f"), &d, &mut never).unwrap().unwrap();
    assert_eq!(out, d.join("f"));
    assert!(!s.join("f").exists());
    assert_eq!(read(&out), "x");
}

#[test]
fn move_conflict_keep_both() {
    let (_t, s, d) = two_dirs();
    write(&s.join("f"), "new");
    write(&d.join("f"), "old");
    let out = move_item(&s.join("f"), &d, &mut |_| ConflictChoice::KeepBoth)
        .unwrap()
        .unwrap();
    assert_eq!(out, d.join("f 2"));
    assert!(!s.join("f").exists());
}

#[test]
fn link_creates_symlink() {
    let (_t, s, d) = two_dirs();
    write(&s.join("f"), "x");
    let out = link_item(&s.join("f"), &d, &mut never).unwrap().unwrap();
    assert_eq!(fs::read_link(&out).unwrap(), s.join("f"));
    assert_eq!(read(&out), "x");
}

#[test]
fn copy_preserves_xattr_and_mtime() {
    let (_t, s, d) = two_dirs();
    let f = s.join("f");
    write(&f, "x");
    assert!(
        Command::new("xattr")
            .args(["-w", "com.ferrite.test", "hello"])
            .arg(&f)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("touch")
            .args(["-t", "202001020304"])
            .arg(&f)
            .status()
            .unwrap()
            .success()
    );
    let out = copy_item(&f, &d, &mut never).unwrap().unwrap();
    let x = Command::new("xattr")
        .args(["-p", "com.ferrite.test"])
        .arg(&out)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&x.stdout).trim(), "hello");
    assert_eq!(
        fs::metadata(&out).unwrap().modified().unwrap(),
        fs::metadata(&f).unwrap().modified().unwrap()
    );
}

#[test]
fn copy_dir_recursive() {
    let (_t, s, d) = two_dirs();
    let tree = s.join("tree");
    fs::create_dir_all(tree.join("a/b")).unwrap();
    write(&tree.join("a/b/c.txt"), "deep");
    std::os::unix::fs::symlink("a/b/c.txt", tree.join("lnk")).unwrap();
    let out = copy_item(&tree, &d, &mut never).unwrap().unwrap();
    assert_eq!(read(&out.join("a/b/c.txt")), "deep");
    assert_eq!(
        fs::read_link(out.join("lnk")).unwrap(),
        PathBuf::from("a/b/c.txt")
    );
}

#[test]
fn duplicate_naming() {
    let t = TempDir::new().unwrap();
    write(&t.path().join("a.txt"), "1");
    let d1 = duplicate(&t.path().join("a.txt")).unwrap();
    assert_eq!(d1, t.path().join("a copy.txt"));
    let d2 = duplicate(&t.path().join("a.txt")).unwrap();
    assert_eq!(d2, t.path().join("a copy 2.txt"));
    fs::create_dir(t.path().join("dir")).unwrap();
    assert_eq!(
        duplicate(&t.path().join("dir")).unwrap(),
        t.path().join("dir copy")
    );
}

#[test]
fn trash_item_moves_to_trash() {
    let trash = stand_in_trash();
    let t = TempDir::new().unwrap();
    let f = t
        .path()
        .join(format!("ferrite-trash-test-{}", std::process::id()));
    write(&f, "bye");
    let in_trash = trash_item(&f).unwrap();
    assert!(!f.exists());
    assert_eq!(read(&in_trash), "bye");
    assert!(in_trash.starts_with(trash));
    fs::remove_file(in_trash).unwrap();
}

/// A throwaway Trash for this test run; the real Trash is never touched.
fn stand_in_trash() -> &'static Path {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let d = TempDir::new().unwrap().keep();
        fs_core::use_stand_in_trash(&d);
        d
    })
}

/// The same folder reached through a symlinked spelling (/var → /private/var).
fn other_spelling(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix("/private") {
        Some(rest) => PathBuf::from(rest),
        None => PathBuf::from(format!("/private{s}")),
    }
}

#[test]
fn copy_onto_same_file_via_other_spelling_keeps_both_without_prompt() {
    let t = TempDir::new().unwrap();
    let f = t.path().join("f.txt");
    write(&f, "x");
    let dir2 = other_spelling(t.path());
    assert!(dir2.is_dir());
    let out = copy_item(&f, &dir2, &mut never).unwrap().unwrap();
    assert_eq!(out.file_name().unwrap(), "f 2.txt");
    assert_eq!(read(&f), "x");
}

#[test]
fn move_onto_same_file_via_other_spelling_is_noop() {
    let t = TempDir::new().unwrap();
    let f = t.path().join("f.txt");
    write(&f, "x");
    let dir2 = other_spelling(t.path());
    let out = move_item(&f, &dir2, &mut never).unwrap();
    assert!(out.is_some());
    assert_eq!(read(&f), "x", "source must not be trashed or moved");
}
