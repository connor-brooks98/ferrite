use disktools::{FallbackTrash, Trasher, needs_admin, summarize_skips};
use fs_core::FsError;
use std::cell::Cell;
use std::path::{Path, PathBuf};

fn p(s: &str) -> PathBuf {
    PathBuf::from(s)
}

#[test]
fn many_copies_become_one_line() {
    let mut skips = Vec::new();
    for i in 0..909 {
        skips.push((
            p(&format!("/Users/me/Documents/Notebook/run{i}/data/uploads/MORE PQ's.pdf")),
            "macOS didn't allow moving it".to_string(),
        ));
    }
    skips.push((p("/Applications/Tool/popup.app"), "needs an administrator password".into()));
    let lines = summarize_skips(&skips, Path::new("/Users/me"), 8);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(
        lines[0],
        "909 copies of “MORE PQ's.pdf” in ~/Documents/Notebook — macOS didn't allow moving it"
    );
    assert_eq!(lines[1], "“popup.app” in /Applications/Tool — needs an administrator password");
}

#[test]
fn list_is_capped() {
    let skips: Vec<(PathBuf, String)> = (0..30)
        .map(|i| (p(&format!("/t/f{i}.bin")), "it changed since the scan".into()))
        .collect();
    let lines = summarize_skips(&skips, Path::new("/Users/me"), 5);
    assert_eq!(lines.len(), 6);
    assert_eq!(lines[5], "…and 25 more");
}

struct Fake {
    result: fn(&Path) -> Result<PathBuf, FsError>,
    calls: Cell<usize>,
}

impl Trasher for Fake {
    fn trash(&self, p: &Path) -> Result<PathBuf, FsError> {
        self.calls.set(self.calls.get() + 1);
        (self.result)(p)
    }
}

#[test]
fn fallback_only_for_permission_errors() {
    let dir = tempfile::TempDir::new().unwrap();
    let x = dir.path().join("x");
    std::fs::write(&x, b"x").unwrap();
    let x = x.as_path();
    let denied = Fake {
        result: |p| Err(FsError::PermissionDenied(p.to_path_buf())),
        calls: Cell::new(0),
    };
    let finder = Fake {
        result: |_| Ok(PathBuf::from("/Users/me/.Trash/x")),
        calls: Cell::new(0),
    };
    let t = FallbackTrash { primary: &denied, fallback: &finder };
    assert_eq!(t.trash(x).unwrap(), PathBuf::from("/Users/me/.Trash/x"));
    assert_eq!(finder.calls.get(), 1);

    let missing = Fake {
        result: |p| Err(FsError::NotFound(p.to_path_buf())),
        calls: Cell::new(0),
    };
    let t = FallbackTrash { primary: &missing, fallback: &finder };
    assert!(t.trash(x).is_err());
    assert_eq!(finder.calls.get(), 1, "a missing item isn't retried elsewhere");

    let ok = Fake {
        result: |_| Ok(PathBuf::from("/t")),
        calls: Cell::new(0),
    };
    let t = FallbackTrash { primary: &ok, fallback: &finder };
    assert!(t.trash(x).is_ok());
    assert_eq!(finder.calls.get(), 1);
}

#[test]
fn root_owned_items_need_an_administrator() {
    assert!(needs_admin(Path::new("/bin/ls")), "root-owned, in a root-owned folder");
    let t = tempfile::TempDir::new().unwrap();
    let f = t.path().join("mine.txt");
    std::fs::write(&f, b"x").unwrap();
    assert!(!needs_admin(&f));
}
