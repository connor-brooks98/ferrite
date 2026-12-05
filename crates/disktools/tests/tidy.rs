use disktools::{apply_tidy, folder_for, plan_tidy, undo_tidy};
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

/// "Now" an hour ahead, so files written by the test count as settled (not just downloaded).
fn later() -> SystemTime {
    SystemTime::now() + Duration::from_secs(3600)
}

fn touch(dir: &Path, name: &str) {
    fs::write(dir.join(name), name.as_bytes()).unwrap();
}

fn plan_map(dir: &Path, now: SystemTime) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = plan_tidy(dir, now)
        .unwrap()
        .into_iter()
        .map(|m| {
            (
                m.from.file_name().unwrap().to_string_lossy().into_owned(),
                m.folder.to_string(),
            )
        })
        .collect();
    v.sort();
    v
}

/// Extension → Tidy folder (packages such as .app and .key are folders on disk).
#[test]
fn folder_names() {
    use fs_core::{EntryFlags, kind_for};
    let table: &[(&str, bool, &str)] = &[
        ("scan.pdf", false, "PDFs"),
        ("Lecture 4.PDF", false, "PDFs"),
        ("essay.docx", false, "Documents"),
        ("essay.doc", false, "Documents"),
        ("notes.pages", true, "Documents"),
        ("letter.rtf", false, "Documents"),
        ("readme.txt", false, "Documents"),
        ("notes.md", false, "Documents"),
        ("book.epub", false, "Documents"),
        ("talk.pptx", false, "Presentations"),
        ("talk.ppt", false, "Presentations"),
        ("talk.key", true, "Presentations"),
        ("slides.odp", false, "Presentations"),
        ("budget.xlsx", false, "Spreadsheets"),
        ("budget.xls", false, "Spreadsheets"),
        ("budget.numbers", true, "Spreadsheets"),
        ("data.csv", false, "Spreadsheets"),
        ("data.tsv", false, "Spreadsheets"),
        ("sheet.ods", false, "Spreadsheets"),
        ("bracket.stl", false, "3D Models"),
        ("plate.3mf", false, "3D Models"),
        ("part.step", false, "3D Models"),
        ("part.stp", false, "3D Models"),
        ("mesh.obj", false, "3D Models"),
        ("design.f3d", false, "3D Models"),
        ("box.scad", false, "3D Models"),
        ("print.gcode", false, "3D Models"),
        ("part.iges", false, "3D Models"),
        ("script.py", false, "Code"),
        ("main.rs", false, "Code"),
        ("config.json", false, "Code"),
        ("page.html", false, "Code"),
        ("Inter.ttf", false, "Fonts"),
        ("Inter.otf", false, "Fonts"),
        ("Inter.woff2", false, "Fonts"),
        ("photo.jpg", false, "Images"),
        ("photo.HEIC", false, "Images"),
        ("clip.mov", false, "Videos"),
        ("song.mp3", false, "Audio"),
        ("files.zip", false, "Archives"),
        ("files.tar.gz", false, "Archives"),
        ("setup.dmg", false, "Installers"),
        ("setup.pkg", false, "Installers"),
        ("Tool.app", true, "Installers"),
        ("mystery.xyz", false, "Other"),
        ("noextension", false, "Other"),
    ];
    for &(name, pkg, want) in table {
        let flags = if pkg {
            EntryFlags::DIR | EntryFlags::PACKAGE
        } else {
            EntryFlags::empty()
        };
        let got = folder_for(name, kind_for(name, flags));
        assert_eq!(got, want, "{name}");
        assert!(disktools::TIDY_FOLDERS.contains(&got), "{got} is a Tidy folder");
    }
}

#[test]
fn plan_sorts_by_kind() {
    let t = TempDir::new().unwrap();
    let d = t.path();
    for n in ["a.jpg", "b.pdf", "c.mov", "d.mp3", "e.zip", "f.dmg", "g.xyz", "h.stl"] {
        touch(d, n);
    }
    fs::create_dir_all(d.join("Thing.app/Contents")).unwrap();
    assert_eq!(
        plan_map(d, later()),
        [
            ("Thing.app".into(), "Installers".into()),
            ("a.jpg".into(), "Images".into()),
            ("b.pdf".into(), "PDFs".into()),
            ("c.mov".into(), "Videos".into()),
            ("d.mp3".into(), "Audio".into()),
            ("e.zip".into(), "Archives".into()),
            ("f.dmg".into(), "Installers".into()),
            ("g.xyz".into(), "Other".into()),
            ("h.stl".into(), "3D Models".into()),
        ]
    );
}

#[test]
fn skips_partial_recent_hidden_and_folders() {
    let t = TempDir::new().unwrap();
    let d = t.path();
    for n in ["x.crdownload", "y.part", "w.partial", ".DS_Store", ".secret.pdf"] {
        touch(d, n);
    }
    fs::create_dir_all(d.join("z.download")).unwrap(); // Safari's in-progress bundle
    fs::create_dir_all(d.join("Stuff")).unwrap();
    fs::create_dir_all(d.join("Images")).unwrap();
    touch(d, "fresh.jpg");
    assert!(
        plan_map(d, later())
            .iter()
            .all(|(n, _)| n == "fresh.jpg"),
        "only the finished, visible file is planned"
    );
    // With the real clock, fresh.jpg was modified in the last minute: left alone too.
    assert!(plan_map(d, SystemTime::now()).is_empty());
}

#[test]
fn never_overwrites() {
    let t = TempDir::new().unwrap();
    let d = t.path();
    fs::create_dir_all(d.join("Images")).unwrap();
    fs::write(d.join("Images/a.jpg"), b"already here").unwrap();
    fs::write(d.join("a.jpg"), b"the new one").unwrap();
    let plan = plan_tidy(d, later()).unwrap();
    let r = apply_tidy(d, &plan, later());
    assert!(r.skipped.is_empty(), "{:?}", r.skipped);
    assert_eq!(fs::read(d.join("Images/a.jpg")).unwrap(), b"already here");
    assert_eq!(fs::read(d.join("Images/a 2.jpg")).unwrap(), b"the new one");
    assert!(!d.join("a.jpg").exists());
    assert!(r.created.is_empty(), "Images existed already");
}

#[test]
fn undo_restores_and_removes_only_empty_created_folders() {
    let t = TempDir::new().unwrap();
    let d = t.path();
    fs::create_dir_all(d.join("Images")).unwrap();
    for n in ["a.jpg", "b.pdf", "c.mov"] {
        touch(d, n);
    }
    let plan = plan_tidy(d, later()).unwrap();
    let r = apply_tidy(d, &plan, later());
    assert_eq!(r.moved.len(), 3);
    let mut created: Vec<String> = r
        .created
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    created.sort();
    assert_eq!(created, ["PDFs", "Videos"]);
    // Something new lands in Videos after tidying: that folder must survive the undo.
    touch(&d.join("Videos"), "mine.mov");
    let errors = undo_tidy(&r);
    assert!(errors.is_empty(), "{errors:?}");
    for n in ["a.jpg", "b.pdf", "c.mov"] {
        assert!(d.join(n).exists(), "{n} restored");
    }
    assert!(!d.join("PDFs").exists(), "empty folder Tidy made is removed");
    assert!(d.join("Videos/mine.mov").exists());
    assert!(d.join("Images").is_dir(), "a folder that existed before stays");
}

#[test]
fn apply_skips_file_changed_since_plan() {
    let t = TempDir::new().unwrap();
    let d = t.path();
    for n in ["a.jpg", "b.pdf", "c.mov"] {
        touch(d, n);
    }
    let plan = plan_tidy(d, later()).unwrap();
    fs::remove_file(d.join("a.jpg")).unwrap();
    fs::write(d.join("b.pdf"), b"a much longer pdf than before").unwrap();
    let r = apply_tidy(d, &plan, later());
    assert_eq!(r.moved.len(), 1);
    assert_eq!(r.skipped.len(), 2);
    assert!(d.join("b.pdf").exists());
    assert!(d.join("Videos/c.mov").exists());
}

#[test]
fn undo_restores_original_name_after_a_clash() {
    let t = TempDir::new().unwrap();
    let d = t.path();
    fs::create_dir_all(d.join("Images")).unwrap();
    fs::write(d.join("Images/a.jpg"), b"already here").unwrap();
    fs::write(d.join("a.jpg"), b"the new one").unwrap();
    let plan = plan_tidy(d, later()).unwrap();
    let r = apply_tidy(d, &plan, later());
    assert!(d.join("Images/a 2.jpg").exists());
    assert!(undo_tidy(&r).is_empty());
    assert_eq!(fs::read(d.join("a.jpg")).unwrap(), b"the new one", "back under its own name");
    assert_eq!(fs::read(d.join("Images/a.jpg")).unwrap(), b"already here");
    assert!(!d.join("a 2.jpg").exists());
}
