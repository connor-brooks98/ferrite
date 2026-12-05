use fs_core::{
    ConflictChoice, UndoLog, UndoRecord, move_item, new_folder, rename_item, trash_item,
};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

fn uniq(t: &TempDir, base: &str) -> PathBuf {
    t.path()
        .join(format!("ferrite-undo-{base}-{}", std::process::id()))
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

#[test]
fn trash_then_undo_restores() {
    stand_in_trash();
    let t = TempDir::new().unwrap();
    let f = uniq(&t, "trash");
    fs::write(&f, "keep me").unwrap();
    let in_trash = trash_item(&f).unwrap();
    assert!(!f.exists());
    assert!(in_trash.exists());
    let mut log = UndoLog::default();
    log.push(UndoRecord::Trashed {
        original: f.clone(),
        in_trash: in_trash.clone(),
    });
    let undone = log.undo().unwrap();
    assert!(matches!(undone, Some(UndoRecord::Trashed { .. })));
    assert_eq!(fs::read_to_string(&f).unwrap(), "keep me");
    assert!(!in_trash.exists());
    assert!(log.undo().unwrap().is_none());
}

#[test]
fn undo_rename() {
    let t = TempDir::new().unwrap();
    let a = t.path().join("a");
    fs::write(&a, "1").unwrap();
    let b = rename_item(&a, "b").unwrap();
    let mut log = UndoLog::default();
    log.push(UndoRecord::Renamed {
        from: a.clone(),
        to: b.clone(),
    });
    log.undo().unwrap();
    assert!(a.exists());
    assert!(!b.exists());
}

#[test]
fn undo_move() {
    let t = TempDir::new().unwrap();
    let d = t.path().join("d");
    fs::create_dir(&d).unwrap();
    let f = t.path().join("f");
    fs::write(&f, "1").unwrap();
    let to = move_item(&f, &d, &mut |_| ConflictChoice::Skip)
        .unwrap()
        .unwrap();
    let mut log = UndoLog::default();
    log.push(UndoRecord::Moved {
        from: f.clone(),
        to: to.clone(),
    });
    log.undo().unwrap();
    assert!(f.exists());
    assert!(!to.exists());
}

#[test]
fn undo_created_folder_trashes_it() {
    stand_in_trash();
    let t = TempDir::new().unwrap();
    let parent = uniq(&t, "created");
    fs::create_dir(&parent).unwrap();
    let p = new_folder(&parent).unwrap();
    // Give the folder a unique name so the Trash copy can be found and removed.
    let named = rename_item(
        &p,
        &format!("ferrite-undo-newfolder-{}", std::process::id()),
    )
    .unwrap();
    let mut log = UndoLog::default();
    log.push(UndoRecord::Created {
        path: named.clone(),
    });
    log.undo().unwrap();
    assert!(!named.exists());
    assert!(stand_in_trash().join(named.file_name().unwrap()).exists());
}

#[test]
fn undo_batch_reverse_order() {
    // a → b, then b → c. Undoing the batch must go c → b → a.
    let t = TempDir::new().unwrap();
    let a = t.path().join("a");
    fs::write(&a, "1").unwrap();
    let b = rename_item(&a, "b").unwrap();
    let c = rename_item(&b, "c").unwrap();
    let mut log = UndoLog::default();
    log.push(UndoRecord::Batch(vec![
        UndoRecord::Renamed {
            from: a.clone(),
            to: b.clone(),
        },
        UndoRecord::Renamed {
            from: b.clone(),
            to: c.clone(),
        },
    ]));
    log.undo().unwrap();
    assert!(a.exists());
    assert!(!b.exists() && !c.exists());
}

#[test]
fn undo_restore_conflict_uses_unique_name() {
    stand_in_trash();
    let t = TempDir::new().unwrap();
    let f = uniq(&t, "conflict");
    fs::write(&f, "original").unwrap();
    let in_trash = trash_item(&f).unwrap();
    fs::write(&f, "newcomer").unwrap(); // something now occupies the old name
    let mut log = UndoLog::default();
    log.push(UndoRecord::Trashed {
        original: f.clone(),
        in_trash,
    });
    log.undo().unwrap();
    assert_eq!(fs::read_to_string(&f).unwrap(), "newcomer");
    let restored = Path::new(&format!("{} 2", f.display())).to_path_buf();
    assert_eq!(fs::read_to_string(restored).unwrap(), "original");
}

#[test]
fn cap_500() {
    let mut log = UndoLog::default();
    for i in 0..600 {
        log.push(UndoRecord::Created {
            path: PathBuf::from(format!("/nonexistent/{i}")),
        });
    }
    assert_eq!(log.len(), 500);
    // The oldest 100 were dropped; the newest is on top.
    assert!(matches!(log.peek(), Some(UndoRecord::Created { path }) if path.ends_with("599")));
}

#[test]
fn undo_batch_skips_failed_and_does_not_jam() {
    // Move a, b, c into d; then b's moved copy disappears. Undo must restore a and c, report b,
    // and not leave a stuck record that blocks older history.
    let t = TempDir::new().unwrap();
    let d = t.path().join("d");
    fs::create_dir(&d).unwrap();
    let mut recs = Vec::new();
    for n in ["a", "b", "c"] {
        let p = t.path().join(n);
        fs::write(&p, n).unwrap();
        let to = move_item(&p, &d, &mut |_| ConflictChoice::Skip)
            .unwrap()
            .unwrap();
        recs.push(UndoRecord::Moved { from: p, to });
    }
    fs::remove_file(d.join("b")).unwrap();
    let older = t.path().join("older");
    fs::write(&older, "x").unwrap();
    let renamed = rename_item(&older, "older2").unwrap();
    let mut log = UndoLog::default();
    log.push(UndoRecord::Renamed {
        from: older.clone(),
        to: renamed,
    });
    log.push(UndoRecord::Batch(recs));
    assert!(log.undo().is_err(), "the missing item is reported");
    assert!(t.path().join("a").exists() && t.path().join("c").exists());
    // The next undo reaches the older rename instead of failing again.
    log.undo().unwrap();
    assert!(older.exists());
}
