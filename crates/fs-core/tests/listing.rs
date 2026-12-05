use fs_core::{EntryFlags, FsError, Kind, ListOptions, kind_for, list_dir};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::time::Instant;
use tempfile::TempDir;

fn hidden() -> ListOptions {
    ListOptions { show_hidden: false }
}
fn shown() -> ListOptions {
    ListOptions { show_hidden: true }
}

#[test]
fn lists_files_and_dirs() {
    let t = TempDir::new().unwrap();
    fs::write(t.path().join("a.txt"), b"hello").unwrap();
    fs::create_dir(t.path().join("b")).unwrap();
    let mut v = list_dir(t.path(), &hidden()).unwrap();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    assert_eq!(v.len(), 2);
    assert_eq!(v[0].name, "a.txt");
    assert_eq!(v[0].size, 5);
    assert_eq!(v[0].kind, Kind::Text);
    assert!(!v[0].flags.is_dir());
    assert_eq!(v[1].name, "b");
    assert!(v[1].flags.is_dir());
    assert_eq!(v[1].kind, Kind::Folder);
    assert_eq!(v[0].path, t.path().join("a.txt"));
}

#[test]
fn hides_dotfiles_unless_show_hidden() {
    let t = TempDir::new().unwrap();
    fs::write(t.path().join(".secret"), b"x").unwrap();
    assert_eq!(list_dir(t.path(), &hidden()).unwrap().len(), 0);
    let v = list_dir(t.path(), &shown()).unwrap();
    assert_eq!(v.len(), 1);
    assert!(v[0].flags.is_hidden());
}

#[test]
fn hides_uf_hidden_flag() {
    let t = TempDir::new().unwrap();
    let p = t.path().join("x");
    fs::write(&p, b"x").unwrap();
    assert!(
        Command::new("chflags")
            .arg("hidden")
            .arg(&p)
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(list_dir(t.path(), &hidden()).unwrap().len(), 0);
    let v = list_dir(t.path(), &shown()).unwrap();
    assert_eq!(v.len(), 1);
    assert!(v[0].flags.is_hidden());
    assert!(v[0].flags.contains(EntryFlags::HIDDEN));
}

#[test]
fn flags_symlink_and_package() {
    let t = TempDir::new().unwrap();
    fs::write(t.path().join("a.txt"), b"x").unwrap();
    std::os::unix::fs::symlink("a.txt", t.path().join("link")).unwrap();
    fs::create_dir(t.path().join("Foo.app")).unwrap();
    let v = list_dir(t.path(), &hidden()).unwrap();
    let link = v.iter().find(|e| e.name == "link").unwrap();
    assert!(link.flags.contains(EntryFlags::SYMLINK));
    let app = v.iter().find(|e| e.name == "Foo.app").unwrap();
    assert!(app.flags.is_package());
    assert!(app.flags.is_dir());
    assert_eq!(app.kind, Kind::Application);
}

#[test]
fn lists_unicode_and_odd_names() {
    let t = TempDir::new().unwrap();
    let long = "x".repeat(255);
    let names = [
        "caf\u{e9}.txt".to_string(), // NFC
        "e\u{301}".to_string(),      // NFD
        "\u{1F680}.md".to_string(),
        "a:b".to_string(),
        long,
    ];
    for n in &names {
        fs::write(t.path().join(n), b"x").unwrap();
    }
    let v = list_dir(t.path(), &hidden()).unwrap();
    assert_eq!(v.len(), 5);
    for e in &v {
        assert!(e.path.exists(), "path does not round-trip: {:?}", e.path);
        assert_eq!(e.path.file_name().unwrap().to_str().unwrap(), e.name);
    }
    assert!(v.iter().any(|e| e.name.len() == 255));
}

#[test]
fn list_dir_permission_denied_is_error_kind() {
    let t = TempDir::new().unwrap();
    let d = t.path().join("locked");
    fs::create_dir(&d).unwrap();
    fs::set_permissions(&d, fs::Permissions::from_mode(0o000)).unwrap();
    let r = list_dir(&d, &hidden());
    fs::set_permissions(&d, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(r, Err(FsError::PermissionDenied(_))), "got {r:?}");
}

#[test]
fn missing_dir_is_not_found() {
    let t = TempDir::new().unwrap();
    let r = list_dir(&t.path().join("nope"), &hidden());
    assert!(matches!(r, Err(FsError::NotFound(_))), "got {r:?}");
}

#[test]
fn added_time_present() {
    let t = TempDir::new().unwrap();
    fs::write(t.path().join("f"), b"x").unwrap();
    let v = list_dir(t.path(), &hidden()).unwrap();
    assert!(v[0].added.is_some());
}

#[test]
fn kind_table() {
    let f = EntryFlags::empty();
    let cases = [
        ("a.pdf", Kind::Pdf),
        ("a.png", Kind::Image),
        ("a.HEIC", Kind::Image),
        ("a.mov", Kind::Video),
        ("a.mp4", Kind::Video),
        ("a.mp3", Kind::Audio),
        ("a.m4a", Kind::Audio),
        ("a.zip", Kind::Archive),
        ("a.tar.gz", Kind::Archive),
        ("a.dmg", Kind::Installer),
        ("a.pkg", Kind::Installer),
        ("a.rs", Kind::Code),
        ("a.py", Kind::Code),
        ("a.docx", Kind::Document),
        ("a.txt", Kind::Text),
        ("a.ABC", Kind::Other),
        ("noext", Kind::Other),
    ];
    for (n, k) in cases {
        assert_eq!(kind_for(n, f), k, "{n}");
    }
    // `.pages` is a document package (a directory on disk).
    assert_eq!(
        kind_for("a.pages", EntryFlags::DIR | EntryFlags::PACKAGE),
        Kind::Document
    );
    assert_eq!(kind_for("x", EntryFlags::DIR), Kind::Folder);
}

#[test]
#[ignore]
fn list_100k_under_400ms() {
    let t = TempDir::new().unwrap();
    for i in 0..100_000 {
        fs::File::create(t.path().join(format!("f{i}"))).unwrap();
    }
    let start = Instant::now();
    let v = list_dir(t.path(), &hidden()).unwrap();
    let el = start.elapsed();
    assert_eq!(v.len(), 100_000);
    eprintln!("list_dir 100k: {el:?}");
    assert!(el.as_millis() < 400, "{el:?}");
}

#[test]
fn system_registered_package_is_package() {
    // .xcarchive isn't in the fixed list; the system registers it as a package (Xcode installed).
    let t = TempDir::new().unwrap();
    fs::create_dir(t.path().join("Thing.xcarchive")).unwrap();
    fs::create_dir(t.path().join("plain.folder")).unwrap();
    let v = list_dir(t.path(), &hidden()).unwrap();
    let pkg = v.iter().find(|e| e.name == "Thing.xcarchive").unwrap();
    assert!(
        pkg.flags.is_package(),
        "registered package type not detected"
    );
    let plain = v.iter().find(|e| e.name == "plain.folder").unwrap();
    assert!(!plain.flags.is_package());
    assert_eq!(plain.kind, Kind::Folder);
}

#[test]
fn package_detection_known_registered_and_bundle_ids() {
    let t = TempDir::new().unwrap();
    let pkgs = [
        "Foo.app",
        "Plug.bundle",
        "Photos Library.photoslibrary",
        "Kit.framework",
        "Notes.rtfd",
        "One.xcarchive",
        "Two.XCARCHIVE",
    ];
    let plain = [
        "com.foo.bar",
        "com.apple.Safari",
        "org.example.thing",
        "com.foo.bar2",
        "net.vendor.helper.bar",
        "plain",
    ];
    for n in pkgs.iter().chain(plain.iter()) {
        fs::create_dir(t.path().join(n)).unwrap();
    }
    // Twice: the second listing is answered from the per-extension cache.
    for _ in 0..2 {
        let v = list_dir(t.path(), &shown()).unwrap();
        for n in pkgs {
            let e = v.iter().find(|e| e.name == n).unwrap();
            assert!(e.flags.is_package(), "{n} should be a package");
        }
        for n in plain {
            let e = v.iter().find(|e| e.name == n).unwrap();
            assert!(!e.flags.is_package(), "{n} should not be a package");
            assert_eq!(e.kind, Kind::Folder, "{n}");
        }
    }
}

/// Set the Finder "has bundle" bit (kHasBundle, 0x2000 in finderFlags) on a folder.
fn set_bundle_bit(p: &std::path::Path) {
    let hex = "0000000000000000200000000000000000000000000000000000000000000000";
    let ok = Command::new("/usr/bin/xattr")
        .args(["-wx", "com.apple.FinderInfo", hex])
        .arg(p)
        .status()
        .unwrap()
        .success();
    assert!(ok);
}

#[test]
fn finder_bundle_bit_makes_a_package_without_poisoning_the_cache() {
    let t = TempDir::new().unwrap();
    for n in ["Bundled", "a.zqxbundled", "b.zqxbundled", "Unbundled"] {
        fs::create_dir(t.path().join(n)).unwrap();
    }
    set_bundle_bit(&t.path().join("Bundled"));
    set_bundle_bit(&t.path().join("a.zqxbundled"));
    let v = list_dir(t.path(), &shown()).unwrap();
    let get = |n: &str| v.iter().find(|e| e.name == n).unwrap().flags.is_package();
    assert!(get("Bundled"));
    assert!(get("a.zqxbundled"));
    // Same extension without the bit: the bit on its sibling says nothing about the type.
    assert!(!get("b.zqxbundled"));
    assert!(!get("Unbundled"));
}
