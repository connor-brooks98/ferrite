use disktools::{Candidate, Category, Rules, freeup_checklist, index_phase, unused_apps};
use fs_core::EntryFlags;
use index::{Index, IndexBuilder, IndexData, Record};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, UNIX_EPOCH};

const NOW: i64 = 1_800_000_000;
const DAY: i64 = 86_400;
const MB: u64 = 1_000_000;

fn rec(name: &str, dir: bool, size: u64, age_days: i64) -> Record {
    let mut flags = if dir {
        EntryFlags::DIR
    } else {
        EntryFlags::empty()
    };
    if dir && name.ends_with(".app") {
        flags.insert(EntryFlags::PACKAGE);
    }
    Record {
        name: name.into(),
        flags,
        kind: fs_core::kind_for(name, flags),
        size,
        alloc_size: size,
        mtime: Some(UNIX_EPOCH + Duration::from_secs((NOW - age_days * DAY) as u64)),
        ctime: None,
        added: None,
    }
}

fn sample() -> Index<IndexData> {
    let mut b = IndexBuilder::new(PathBuf::from("/"));
    let apps = b.push(0, rec("Applications", true, 0, 0));
    let foo_app = b.push(apps, rec("Foo.app", true, 0, 0));
    b.push(foo_app, rec("Contents", true, 0, 0));
    b.push(apps, rec("Safari.app", true, 0, 0));
    let users = b.push(0, rec("Users", true, 0, 0));
    let me = b.push(users, rec("me", true, 0, 0));
    let docs = b.push(me, rec("Documents", true, 0, 0));
    b.push(docs, rec("foo-2.0.zip", false, 3 * MB, 20));
    b.push(docs, rec("foo-bookmarks.zip", false, 3 * MB, 20));
    b.push(docs, rec("movie.mov", false, 600 * MB, 400));
    b.push(docs, rec("notes.zip", false, MB, 20));
    b.push(docs, rec("small.mov", false, 10 * MB, 400));
    let dl = b.push(me, rec("Downloads", true, 0, 0));
    b.push(dl, rec("Foo-1.2.dmg", false, 40 * MB, 10));
    b.push(dl, rec("Screenshot 2026-01-01 at 10.00.00.png", false, MB, 60));
    b.push(dl, rec("ancient.dmg", false, 20 * MB, 100));
    let mut cloudy = rec("cloudy.dmg", false, 70 * MB, 100);
    cloudy.flags.insert(EntryFlags::DATALESS);
    cloudy.alloc_size = 0;
    b.push(dl, cloudy);
    b.push(dl, rec("new.dmg", false, 5 * MB, 2));
    b.push(dl, rec("old.pdf", false, 2 * MB, 100));
    b.push(dl, rec("recent.pdf", false, MB, 5));
    let lib = b.push(me, rec("Library", true, 0, 0));
    let caches = b.push(lib, rec("Caches", true, 0, 0));
    let brew = b.push(caches, rec("Homebrew", true, 0, 0));
    b.push(brew, rec("bottle.tar.gz", false, 5 * MB, 1));
    let dev = b.push(lib, rec("Developer", true, 0, 0));
    let xc = b.push(dev, rec("Xcode", true, 0, 0));
    let dd = b.push(xc, rec("DerivedData", true, 0, 0));
    let pa = b.push(dd, rec("ProjA-xyz", true, 0, 0));
    b.push(pa, rec("build.o", false, 50 * MB, 1));
    let pb = b.push(dd, rec("ProjB", true, 0, 0));
    b.push(pb, rec("build.o", false, 10 * MB, 1));
    b.push(lib, rec("old.dmg", false, 30 * MB, 100));
    let other = b.push(me, rec("other", true, 0, 0));
    let ot = b.push(other, rec("target", true, 0, 0));
    b.push(ot, rec("x", false, MB, 100));
    let proj = b.push(me, rec("proj", true, 0, 0));
    b.push(proj, rec("Cargo.toml", false, 100, 100));
    let t = b.push(proj, rec("target", true, 0, 40));
    let d = b.push(t, rec("debug", true, 0, 40));
    b.push(d, rec("x", false, 100 * MB, 40));
    let proj2 = b.push(me, rec("proj2", true, 0, 0));
    b.push(proj2, rec("Cargo.toml", false, 100, 100));
    let t2 = b.push(proj2, rec("target", true, 0, 1));
    b.push(t2, rec("x", false, MB, 1));
    Index::new(b.finish(), 0)
}

fn rules() -> Rules {
    Rules {
        home: PathBuf::from("/Users/me"),
        apps_dir: PathBuf::from("/Applications"),
        downloads: PathBuf::from("/Users/me/Downloads"),
        now_unix: NOW,
    }
}

fn cat(v: &[(Category, Vec<Candidate>)], c: Category) -> Vec<String> {
    let mut n: Vec<String> = v
        .iter()
        .filter(|(k, _)| *k == c)
        .flat_map(|(_, items)| items.iter().map(|i| i.found.name.clone()))
        .collect();
    n.sort();
    n
}

fn reason(v: &[(Category, Vec<Candidate>)], name: &str) -> String {
    v.iter()
        .flat_map(|(_, items)| items.iter())
        .find(|i| i.found.name == name)
        .map(|i| i.reason.clone())
        .unwrap_or_default()
}

fn phase() -> Vec<(Category, Vec<Candidate>)> {
    index_phase(&sample(), &rules(), &AtomicBool::new(false)).0
}

#[test]
fn installers_old_and_app_zips() {
    let v = phase();
    assert_eq!(
        cat(&v, Category::Installers),
        ["Foo-1.2.dmg", "ancient.dmg", "foo-2.0.zip"]
    );
    assert!(reason(&v, "Foo-1.2.dmg").contains("Foo is already installed"));
    assert!(reason(&v, "foo-2.0.zip").contains("Foo is already installed"));
    assert!(reason(&v, "ancient.dmg").contains("100 days"));
}

#[test]
fn dev_caches_listed_with_rollup_size() {
    let v = phase();
    assert_eq!(cat(&v, Category::DevCaches), ["Homebrew", "ProjA-xyz", "ProjB"]);
    let a = v
        .iter()
        .flat_map(|(_, i)| i.iter())
        .find(|c| c.found.name == "ProjA-xyz")
        .unwrap();
    assert!(a.found.flags.is_dir());
    assert_eq!(a.found.size, 50 * MB);
}

#[test]
fn cargo_target_needs_cargo_toml_and_age() {
    let v = phase();
    let t: Vec<&Candidate> = v
        .iter()
        .filter(|(k, _)| *k == Category::RustTargets)
        .flat_map(|(_, i)| i.iter())
        .collect();
    assert_eq!(t.len(), 1);
    assert_eq!(t[0].found.path, Path::new("/Users/me/proj/target"));
    assert_eq!(t[0].found.size, 100 * MB);
    assert!(!Category::RustTargets.default_on(), "opt-in per item");
}

#[test]
fn large_old_and_old_downloads_and_screenshots() {
    let v = phase();
    assert_eq!(cat(&v, Category::LargeOld), ["movie.mov"]);
    assert_eq!(cat(&v, Category::OldDownloads), ["old.pdf"]);
    assert_eq!(
        cat(&v, Category::Screenshots),
        ["Screenshot 2026-01-01 at 10.00.00.png"]
    );
    for c in [
        Category::LargeOld,
        Category::OldDownloads,
        Category::Screenshots,
        Category::UnusedApps,
    ] {
        assert!(!c.safe() && !c.default_on(), "{c:?} is the user's call");
    }
}

#[test]
fn item_in_one_category_only() {
    let v = phase();
    let mut all: Vec<String> = v
        .iter()
        .flat_map(|(_, i)| i.iter().map(|c| c.found.path.to_string_lossy().into_owned()))
        .collect();
    let n = all.len();
    all.sort();
    all.dedup();
    assert_eq!(all.len(), n);
    assert!(cat(&v, Category::Installers).contains(&"ancient.dmg".to_string()));
    assert!(!cat(&v, Category::OldDownloads).contains(&"ancient.dmg".to_string()));
}

#[test]
fn cloud_only_never_counted() {
    let v = phase();
    assert!(reason(&v, "cloudy.dmg").is_empty(), "cloud-only files aren't listed");
}

#[test]
fn unused_apps_rule() {
    let (_, apps) = index_phase(&sample(), &rules(), &AtomicBool::new(false));
    let names: Vec<&str> = apps.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["Foo.app", "Safari.app"]);
    let last_used = |p: &Path| match p.file_name()?.to_str()? {
        "Foo.app" => Some(NOW - 200 * DAY),
        "Safari.app" => Some(NOW - 400 * DAY),
        _ => None,
    };
    let bundle = |p: &Path| match p.file_name()?.to_str()? {
        "Foo.app" => Some("com.example.foo".to_string()),
        _ => Some("com.apple.Safari".to_string()),
    };
    let u = unused_apps(apps.clone(), NOW, &last_used, &bundle);
    assert_eq!(u.len(), 1, "Apple's own apps are left out");
    assert_eq!(u[0].found.name, "Foo.app");
    assert!(u[0].reason.contains("months"), "{}", u[0].reason);
    let recent = |_: &Path| Some(NOW - 10 * DAY);
    assert!(unused_apps(apps.clone(), NOW, &recent, &bundle).is_empty());
    let unknown = |_: &Path| None;
    assert!(unused_apps(apps, NOW, &unknown, &bundle).is_empty(), "no date: left out");
}

#[test]
fn checklist_ticks_safe_categories_only() {
    let v = phase();
    let c = freeup_checklist(v, |f| f.alloc);
    let installers = c.groups.iter().find(|g| g.title == "Old installers").unwrap();
    assert!(installers.items.iter().all(|i| i.checked));
    let downloads = c.groups.iter().find(|g| g.title == "Old downloads").unwrap();
    assert!(downloads.items.iter().all(|i| !i.checked));
    let targets = c.groups.iter().find(|g| g.title == "Rust build folders").unwrap();
    assert!(targets.items.iter().all(|i| !i.checked));
    // Safe categories come first; biggest items first within a group.
    let first_unsafe = c.groups.iter().position(|g| !g.note.starts_with("Safe")).unwrap();
    assert!(c.groups[..first_unsafe].iter().all(|g| g.note.starts_with("Safe")));
    assert!(installers.items.windows(2).all(|w| w[0].bytes >= w[1].bytes));
}

#[test]
fn app_name_match_needs_a_version_or_nothing_after_it() {
    let v = phase();
    let installers = cat(&v, Category::Installers);
    assert!(installers.contains(&"foo-2.0.zip".to_string()));
    assert!(
        !installers.contains(&"foo-bookmarks.zip".to_string()),
        "a zip that merely starts with an app's name isn't that app's installer"
    );
}

#[test]
fn duplicates_start_unticked() {
    // Owner decision: the user ticks the copies they want gone.
    assert!(Category::Duplicates.safe());
    assert!(!Category::Duplicates.default_on());
}
