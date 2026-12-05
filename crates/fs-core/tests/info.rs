use fs_core::{
    has_hidden_extension, read_comment, set_comment, set_hidden_extension, set_permissions,
};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use tempfile::TempDir;

#[test]
fn set_permissions_mode() {
    let t = TempDir::new().unwrap();
    let f = t.path().join("f");
    fs::write(&f, "").unwrap();
    set_permissions(&f, 0o640).unwrap();
    assert_eq!(
        fs::metadata(&f).unwrap().permissions().mode() & 0o777,
        0o640
    );
}

#[test]
fn hidden_extension_roundtrip() {
    let t = TempDir::new().unwrap();
    let f = t.path().join("doc.txt");
    fs::write(&f, "").unwrap();
    assert!(!has_hidden_extension(&f));
    set_hidden_extension(&f, true).unwrap();
    assert!(has_hidden_extension(&f));
    set_hidden_extension(&f, false).unwrap();
    assert!(!has_hidden_extension(&f));
}

#[test]
fn comment_roundtrip() {
    let t = TempDir::new().unwrap();
    let f = t.path().join("f");
    fs::write(&f, "").unwrap();
    assert_eq!(read_comment(&f), None);
    set_comment(&f, "tax docs 2026 ✓").unwrap();
    assert_eq!(read_comment(&f).as_deref(), Some("tax docs 2026 ✓"));
    set_comment(&f, "").unwrap();
    assert_eq!(read_comment(&f), None);
}

#[test]
fn mode_from_levels_keeps_execute_bits() {
    use fs_core::mode_from_levels;
    // deploy.sh 0755, set everyone → No Access: owner/group keep x.
    assert_eq!(mode_from_levels(0o100755, [6, 4, 0], false) & 0o7777, 0o750);
    // Folder: read implies search (x).
    assert_eq!(mode_from_levels(0o040700, [6, 4, 4], true) & 0o7777, 0o755);
    // A file without x never gains it.
    assert_eq!(mode_from_levels(0o100644, [6, 4, 4], false) & 0o7777, 0o644);
    // setuid etc. preserved.
    assert_eq!(
        mode_from_levels(0o104755, [6, 4, 4], false) & 0o7777,
        0o4755
    );
}
