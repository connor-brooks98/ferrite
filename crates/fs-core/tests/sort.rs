use fs_core::{Entry, EntryFlags, Kind, SortKey, sort_entries};
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

fn e(name: &str, size: u64) -> Entry {
    Entry {
        path: PathBuf::from("/x").join(name),
        name: name.into(),
        kind: Kind::Other,
        flags: EntryFlags::empty(),
        size,
        alloc_size: size,
        modified: UNIX_EPOCH + Duration::from_secs(size),
        created: UNIX_EPOCH,
        added: None,
        dev: 1,
        inode: 1,
    }
}

fn names(v: &[Entry]) -> Vec<&str> {
    v.iter().map(|e| e.name.as_str()).collect()
}

#[test]
fn sort_name_numeric_case_insensitive() {
    let mut v = vec![e("file10", 0), e("File2", 0), e("file1", 0)];
    sort_entries(&mut v, SortKey::Name, true);
    assert_eq!(names(&v), ["file1", "File2", "file10"]);
    sort_entries(&mut v, SortKey::Name, false);
    assert_eq!(names(&v), ["file10", "File2", "file1"]);
}

#[test]
fn sort_name_leading_zeros_and_mixed() {
    let mut v = vec![
        e("img010.png", 0),
        e("img9.png", 0),
        e("Apple", 0),
        e("banana", 0),
    ];
    sort_entries(&mut v, SortKey::Name, true);
    assert_eq!(names(&v), ["Apple", "banana", "img9.png", "img010.png"]);
}

#[test]
fn sort_size_desc_ties_by_name() {
    let mut v = vec![e("b", 5), e("a", 5), e("c", 9)];
    sort_entries(&mut v, SortKey::Size, false);
    assert_eq!(names(&v), ["c", "a", "b"]);
}

#[test]
fn sort_modified_ascending() {
    let mut v = vec![e("new", 30), e("old", 10), e("mid", 20)];
    sort_entries(&mut v, SortKey::Modified, true);
    assert_eq!(names(&v), ["old", "mid", "new"]);
}
