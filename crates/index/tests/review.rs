//! Regressions from the M2 final review.
use index::{Columns, Index, ScanOptions, ScanProgress, scan};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

fn index_of(r: &Path) -> Index<index::IndexData> {
    let o = ScanOptions {
        root: r.to_path_buf(),
        exclude: vec![],
        one_volume: true,
    };
    let (d, _) = scan(&o, &ScanProgress::default()).unwrap();
    Index::new(d, 1_700_000_000)
}

fn tree(t: &TempDir) -> PathBuf {
    let r = t.path().join("r");
    fs::create_dir_all(r.join("a/sub")).unwrap();
    fs::write(r.join("a/x.txt"), vec![b'x'; 10]).unwrap();
    fs::write(r.join("a/sub/deep.txt"), vec![b'x'; 5]).unwrap();
    r
}

#[test]
fn folder_deleted_then_recreated_size() {
    let t = TempDir::new().unwrap();
    let r = tree(&t);
    let mut idx = index_of(&r);
    assert_eq!(idx.rollup_size(&r.join("a")), Some(15));
    // move a away (like Trash), parent event
    fs::rename(r.join("a"), t.path().join("a-trashed")).unwrap();
    idx.apply(index::WatchEvent::DirChanged(r.clone()));
    assert_eq!(idx.rollup_size(&r), Some(0));
    // put back
    fs::rename(t.path().join("a-trashed"), r.join("a")).unwrap();
    idx.apply(index::WatchEvent::DirChanged(r.clone()));
    assert_eq!(idx.rollup_size(&r), Some(15), "root");
    assert_eq!(
        idx.child_folder_sizes(&r).get("a").copied(),
        Some(15),
        "a via child_folder_sizes"
    );
    assert_eq!(idx.rollup_size(&r.join("a")), Some(15), "a");
    assert_eq!(idx.rollup_size(&r.join("a/sub")), Some(5), "a/sub");
}

#[test]
fn corrupt_body_rejected_by_open() {
    let t = TempDir::new().unwrap();
    let r = tree(&t);
    let o = ScanOptions {
        root: r.clone(),
        exclude: vec![],
        one_volume: true,
    };
    let (d, _) = scan(&o, &ScanProgress::default()).unwrap();
    let n = d.len() as usize;
    let f = t.path().join("i.fidx");
    let h = index::Header {
        volume_uuid: [7; 16],
        last_event_id: 1,
        created_unix: 1,
        root: r.clone(),
    };
    index::write(&d, &h, &f).unwrap();
    let mut bytes = fs::read(&f).unwrap();
    // section table follows the header; parent column is section 0, subtree_end section 1
    let root_len = u32::from_le_bytes(bytes[52..56].try_into().unwrap()) as usize;
    let table = (56 + root_len).div_ceil(8) * 8;
    let sub_off = u64::from_le_bytes(bytes[table + 16..table + 24].try_into().unwrap()) as usize;
    for i in 0..n {
        bytes[sub_off + i * 4..sub_off + i * 4 + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    }
    fs::write(&f, &bytes).unwrap();
    let opened = index::open(&f, [7; 16]);
    assert!(
        opened.is_err(),
        "garbage subtree_end column accepted by open()"
    );
}
