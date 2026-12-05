use fs_core::{EntryFlags, Kind};
use index::{
    Columns, Header, IndexBuilder, IndexData, OpenError, Record, lookup, open, path_of, write,
};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

const UUID: [u8; 16] = *b"0123456789abcdef";

fn rec(name: &str, dir: bool, size: u64) -> Record {
    let flags = if dir {
        EntryFlags::DIR
    } else {
        EntryFlags::empty()
    };
    Record {
        name: name.into(),
        flags,
        kind: fs_core::kind_for(name, flags),
        size,
        alloc_size: size.div_ceil(4096) * 4096,
        mtime: Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000)),
        ctime: None,
        added: None,
    }
}

/// /r, /r/a/, /r/a/x.txt (7), /r/a/Café.PDF (9), /r/b/   — pushed in DFS preorder.
fn sample() -> IndexData {
    let mut b = IndexBuilder::new(PathBuf::from("/r"));
    let a = b.push(0, rec("a", true, 0));
    b.push(a, rec("Caf\u{e9}.PDF", false, 9));
    b.push(a, rec("x.txt", false, 7));
    b.push(0, rec("b", true, 0));
    b.finish()
}

fn header() -> Header {
    Header {
        volume_uuid: UUID,
        last_event_id: 42,
        created_unix: 1_700_000_000,
        root: PathBuf::from("/r"),
    }
}

fn id_of(c: &impl Columns, name: &str) -> u32 {
    (0..c.len()).find(|&i| c.name(i) == name).unwrap()
}

#[test]
fn roundtrip_columns() {
    let t = TempDir::new().unwrap();
    let p = t.path().join("i.fidx");
    let d = sample();
    write(&d, &header(), &p).unwrap();
    let m = open(&p, UUID).unwrap();
    assert_eq!(m.len(), d.len());
    assert_eq!(m.header().last_event_id, 42);
    for i in 0..d.len() {
        assert_eq!(m.name(i), d.name(i));
        assert_eq!(m.folded(i), d.folded(i));
        assert_eq!(m.parent(i), d.parent(i));
        assert_eq!(m.subtree(i), d.subtree(i));
        assert_eq!(m.flags(i), d.flags(i));
        assert_eq!(m.kind(i), d.kind(i));
        assert_eq!(m.size(i), d.size(i));
        assert_eq!(m.rollup_size(i), d.rollup_size(i));
        assert_eq!(m.rollup_alloc(i), d.rollup_alloc(i));
        assert_eq!(m.mtime(i), d.mtime(i));
    }
}

#[test]
fn subtree_ranges_are_contiguous() {
    let d = sample();
    let a = id_of(&d, "a");
    let names: Vec<&str> = d.subtree(a).skip(1).map(|i| d.name(i)).collect();
    assert_eq!(names, vec!["Caf\u{e9}.PDF", "x.txt"]);
    assert_eq!(d.subtree(0), 0..d.len());
    let x = id_of(&d, "x.txt");
    assert_eq!(d.subtree(x), x..x + 1);
}

#[test]
fn path_and_lookup_roundtrip() {
    let d = sample();
    for i in 0..d.len() {
        let p = path_of(&d, i);
        assert_eq!(lookup(&d, &p), Some(i), "{p:?}");
    }
    assert_eq!(path_of(&d, 0), Path::new("/r"));
    assert_eq!(path_of(&d, id_of(&d, "x.txt")), Path::new("/r/a/x.txt"));
    assert_eq!(lookup(&d, Path::new("/r/a/nope")), None);
    assert_eq!(lookup(&d, Path::new("/elsewhere")), None);
}

#[test]
fn folded_name_strips_case_and_accents() {
    let d = sample();
    assert_eq!(d.folded(id_of(&d, "Caf\u{e9}.PDF")), b"cafe.pdf");
    // NFD input folds the same way.
    assert_eq!(index::fold("Cafe\u{301}.PDF"), "cafe.pdf");
    assert_eq!(d.folded(id_of(&d, "x.txt")), b"x.txt");
    let _ = Kind::Other;
}

#[test]
fn rollup_sizes() {
    let d = sample();
    assert_eq!(d.rollup_size(id_of(&d, "a")), 16);
    assert_eq!(d.rollup_size(0), 16);
    assert_eq!(d.rollup_size(id_of(&d, "b")), 0);
    assert_eq!(d.rollup_alloc(id_of(&d, "a")), 8192);
}

fn damaged(f: impl FnOnce(&mut Vec<u8>)) -> Result<index::MappedIndex, OpenError> {
    let t = TempDir::new().unwrap();
    let p = t.path().join("i.fidx");
    write(&sample(), &header(), &p).unwrap();
    let mut bytes = fs::read(&p).unwrap();
    f(&mut bytes);
    fs::write(&p, bytes).unwrap();
    open(&p, UUID)
}

#[test]
fn open_rejects_bad_magic() {
    assert!(matches!(damaged(|b| b[0] = b'X'), Err(OpenError::BadMagic)));
}

#[test]
fn open_rejects_old_version() {
    assert!(matches!(
        damaged(|b| b[8..12].copy_from_slice(&0u32.to_le_bytes())),
        Err(OpenError::Version(0))
    ));
}

#[test]
fn open_rejects_uuid_mismatch() {
    let t = TempDir::new().unwrap();
    let p = t.path().join("i.fidx");
    write(&sample(), &header(), &p).unwrap();
    assert!(matches!(
        open(&p, *b"ffffffffffffffff"),
        Err(OpenError::UuidMismatch)
    ));
}

#[test]
fn open_rejects_truncated() {
    assert!(matches!(
        damaged(|b| b.truncate(b.len() - 9)),
        Err(OpenError::Truncated)
    ));
    assert!(matches!(
        damaged(|b| b.truncate(20)),
        Err(OpenError::Truncated)
    ));
}

#[test]
fn open_missing() {
    assert!(matches!(
        open(Path::new("/nonexistent/i.fidx"), UUID),
        Err(OpenError::Missing)
    ));
}

#[test]
fn write_is_atomic() {
    let t = TempDir::new().unwrap();
    let p = t.path().join("i.fidx");
    write(&sample(), &header(), &p).unwrap();
    fs::write(t.path().join("i.fidx.tmp"), b"half a file").unwrap();
    let m = open(&p, UUID).unwrap();
    assert_eq!(m.len(), 5);
}
