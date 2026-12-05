use fs_core::{compress, expand};
use std::fs;
use tempfile::TempDir;

#[test]
fn compress_single_and_expand() {
    let t = TempDir::new().unwrap();
    let d = t.path().join("Report");
    fs::create_dir(&d).unwrap();
    fs::write(d.join("a.txt"), "alpha").unwrap();
    let zip = compress(std::slice::from_ref(&d)).unwrap();
    assert_eq!(zip, t.path().join("Report.zip"));
    fs::remove_dir_all(&d).unwrap();
    let out = expand(&zip).unwrap();
    assert_eq!(out, t.path().join("Report"));
    assert_eq!(fs::read_to_string(out.join("a.txt")).unwrap(), "alpha");
}

#[test]
fn compress_single_file() {
    let t = TempDir::new().unwrap();
    let f = t.path().join("notes.txt");
    fs::write(&f, "n").unwrap();
    assert_eq!(compress(&[f]).unwrap(), t.path().join("notes.txt.zip"));
}

#[test]
fn compress_multi_makes_archive_zip() {
    let t = TempDir::new().unwrap();
    let a = t.path().join("a.txt");
    let b = t.path().join("b.txt");
    fs::write(&a, "A").unwrap();
    fs::write(&b, "B").unwrap();
    let zip = compress(&[a.clone(), b.clone()]).unwrap();
    assert_eq!(zip, t.path().join("Archive.zip"));
    // A second multi-item compress doesn't overwrite the first.
    assert_eq!(compress(&[a, b]).unwrap(), t.path().join("Archive 2.zip"));
    let out = expand(&zip).unwrap();
    assert_eq!(out, t.path().join("Archive"));
    assert_eq!(fs::read_to_string(out.join("a.txt")).unwrap(), "A");
    assert_eq!(fs::read_to_string(out.join("b.txt")).unwrap(), "B");
    // Staging folders are cleaned up: only the originals, the zips and the expansion remain.
    let mut names: Vec<_> = fs::read_dir(t.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(
        names,
        ["Archive", "Archive 2.zip", "Archive.zip", "a.txt", "b.txt"]
    );
}

#[test]
fn expand_unique_name() {
    let t = TempDir::new().unwrap();
    let d = t.path().join("X");
    fs::create_dir(&d).unwrap();
    fs::write(d.join("f"), "1").unwrap();
    let zip = compress(std::slice::from_ref(&d)).unwrap();
    // "X" still exists, so the expansion becomes "X 2".
    assert_eq!(expand(&zip).unwrap(), t.path().join("X 2"));
    assert_eq!(fs::read_to_string(t.path().join("X 2/f")).unwrap(), "1");
}
