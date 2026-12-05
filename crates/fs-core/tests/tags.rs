use fs_core::{Tag, TagColor, read_tags, write_tags};
use std::fs;
use std::process::Command;
use tempfile::TempDir;

/// Bytes the macOS tag API (NSURLTagNamesKey) wrote for tags ["Red", "Work"], captured
/// 2026-11-30 on macOS 27.2. This is the same xattr Finder writes.
const SYSTEM_WRITTEN_HEX: &str = "62706C6973743030A20102555265640A3656576F726B0A30080B110000000000000101000000000000000300000000000000000000000000000018";

fn tag(name: &str, color: TagColor) -> Tag {
    Tag {
        name: name.into(),
        color,
    }
}

#[test]
fn tags_roundtrip() {
    let t = TempDir::new().unwrap();
    let f = t.path().join("f");
    fs::write(&f, "").unwrap();
    assert!(read_tags(&f).is_empty());
    let tags = vec![tag("Red", TagColor::Red), tag("Work", TagColor::None)];
    write_tags(&f, &tags).unwrap();
    assert_eq!(read_tags(&f), tags);
    write_tags(&f, &[]).unwrap();
    assert!(read_tags(&f).is_empty());
}

#[test]
fn reads_finder_written_tag() {
    let t = TempDir::new().unwrap();
    let f = t.path().join("f");
    fs::write(&f, "").unwrap();
    let ok = Command::new("xattr")
        .args([
            "-wx",
            "com.apple.metadata:_kMDItemUserTags",
            SYSTEM_WRITTEN_HEX,
        ])
        .arg(&f)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    assert_eq!(
        read_tags(&f),
        vec![tag("Red", TagColor::Red), tag("Work", TagColor::None)]
    );
}

#[test]
fn written_tags_visible_to_system() {
    let t = TempDir::new().unwrap();
    let f = t.path().join("f");
    fs::write(&f, "").unwrap();
    write_tags(&f, &[tag("Blue", TagColor::Blue)]).unwrap();
    // Ask macOS itself (the API Finder uses) what tags the file has.
    let script = format!(
        "ObjC.import('Foundation'); var u=$.NSURL.fileURLWithPath('{}'); var v=Ref(); \
         u.getResourceValueForKeyError(v, $.NSURLTagNamesKey, null); ObjC.deepUnwrap(v[0]).join(',')",
        f.display()
    );
    let out = Command::new("osascript")
        .args(["-l", "JavaScript", "-e", &script])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "Blue");
}
