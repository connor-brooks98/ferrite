use fs_core::{EntryFlags, Kind};
use index::{Index, IndexBuilder, IndexData, Record, ScanOptions, ScanProgress, scan};
use query::{Chip, Query, search};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, UNIX_EPOCH};

fn rec(name: &str, dir: bool, size: u64, mdays: u64) -> Record {
    let mut flags = if dir {
        EntryFlags::DIR
    } else {
        EntryFlags::empty()
    };
    if name.starts_with('.') {
        flags.insert(EntryFlags::DOTFILE);
    }
    if dir && name.ends_with(".app") {
        flags.insert(EntryFlags::PACKAGE);
    }
    Record {
        name: name.into(),
        flags,
        kind: fs_core::kind_for(name, flags),
        size,
        alloc_size: size,
        mtime: Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000 + mdays * 86_400)),
        ctime: None,
        added: None,
    }
}

/// /: Users/me/{Documents/{report.pdf, big report.pdf, reports/, Report}, Library/report.txt,
/// proj/node_modules/report.js, .hidden-report, Foo.app/Contents/report.plist}, System/report
fn sample() -> Index<IndexData> {
    let mut b = IndexBuilder::new(PathBuf::from("/"));
    let sys = b.push(0, rec("System", true, 0, 0));
    b.push(sys, rec("report", false, 1, 0));
    let users = b.push(0, rec("Users", true, 0, 0));
    let me = b.push(users, rec("me", true, 0, 0));
    let hid = b.push(me, rec(".hidden-report", false, 5, 0));
    let _ = hid;
    let docs = b.push(me, rec("Documents", true, 0, 0));
    b.push(docs, rec("Report", false, 10, 1));
    b.push(docs, rec("big report.pdf", false, 9_000_000, 3));
    b.push(docs, rec("report.pdf", false, 2_000, 2));
    let reports = b.push(docs, rec("reports", true, 0, 0));
    b.push(reports, rec("old-report.txt", false, 50, 0));
    let app = b.push(me, rec("Foo.app", true, 0, 0));
    let contents = b.push(app, rec("Contents", true, 0, 0));
    b.push(contents, rec("report.plist", false, 1, 0));
    let lib = b.push(me, rec("Library", true, 0, 0));
    b.push(lib, rec("report.txt", false, 1, 0));
    let proj = b.push(me, rec("proj", true, 0, 0));
    let nm = b.push(proj, rec("node_modules", true, 0, 0));
    b.push(nm, rec("report.js", false, 1, 0));
    Index::new(b.finish(), 1_700_000_000)
}

fn q(terms: &[&str]) -> Query {
    Query {
        terms: terms.iter().map(|s| s.to_string()).collect(),
        home: PathBuf::from("/Users/me"),
        ..Default::default()
    }
}

fn names(r: &query::Results) -> Vec<String> {
    r.rows.iter().map(|e| e.name.clone()).collect()
}

fn run(idx: &Index<IndexData>, query: &Query) -> query::Results {
    search(idx, query, 100, &AtomicBool::new(false))
}

#[test]
fn ranks_exact_then_prefix_then_substring() {
    let r = run(&sample(), &q(&["report"]));
    // exact "Report" > prefix ("reports", "report.pdf") > word-boundary ("big report.pdf") > substring.
    let n = names(&r);
    assert_eq!(n[0], "Report");
    let pos = |s: &str| n.iter().position(|x| x == s).unwrap();
    assert!(pos("report.pdf") < pos("big report.pdf"));
    assert!(pos("big report.pdf") < pos("old-report.txt"));
}

#[test]
fn default_excludes_library_node_modules_bundle_contents_system_hidden() {
    let n = names(&run(&sample(), &q(&["report"])));
    for hidden in ["report.txt", "report.js", "report.plist", ".hidden-report"] {
        assert!(
            !n.contains(&hidden.to_string()),
            "{hidden} should be excluded by default: {n:?}"
        );
    }
    assert!(!n.iter().any(|x| x == "report"), "/System excluded: {n:?}");
}

#[test]
fn include_system_shows_them() {
    let mut query = q(&["report"]);
    query.include_system = true;
    let n = names(&run(&sample(), &query));
    for s in ["report.txt", "report.js", "report.plist", "report"] {
        assert!(n.contains(&s.to_string()), "{s} missing: {n:?}");
    }
}

#[test]
fn hidden_follow_toggle() {
    let mut query = q(&["hidden"]);
    assert!(run(&sample(), &query).rows.is_empty());
    query.show_hidden = true;
    assert_eq!(names(&run(&sample(), &query)), [".hidden-report"]);
}

#[test]
fn scope_limits_to_subtree() {
    let mut query = q(&["report"]);
    query.scope = Some(PathBuf::from("/Users/me/Documents/reports"));
    assert_eq!(names(&run(&sample(), &query)), ["old-report.txt"]);
}

#[test]
fn size_and_kind_chips_filter() {
    let mut query = q(&[]);
    query.chips = vec![Chip::Kind(Kind::Pdf), Chip::SizeOver(5_000_000)];
    assert_eq!(names(&run(&sample(), &query)), ["big report.pdf"]);
    query.chips = vec![
        Chip::Within(PathBuf::from("/Users/me/Documents")),
        Chip::Ext("txt".into()),
    ];
    assert_eq!(names(&run(&sample(), &query)), ["old-report.txt"]);
}

#[test]
fn total_counts_all_matches_beyond_limit() {
    let r = search(&sample(), &q(&["report"]), 2, &AtomicBool::new(false));
    assert_eq!(r.rows.len(), 2);
    assert_eq!(r.total, 5);
}

#[test]
fn overlay_entries_found_and_removed_ids_skipped() {
    let t = tempfile::TempDir::new().unwrap();
    let r = t.path().join("r");
    std::fs::create_dir_all(&r).unwrap();
    std::fs::write(r.join("alpha-old.txt"), "x").unwrap();
    let (d, _) = scan(
        &ScanOptions {
            root: r.clone(),
            exclude: vec![],
            one_volume: true,
        },
        &ScanProgress::default(),
    )
    .unwrap();
    let mut idx = Index::new(d, 0);
    std::fs::remove_file(r.join("alpha-old.txt")).unwrap();
    std::fs::write(r.join("alpha-new.txt"), "x").unwrap();
    idx.refresh_dir(&r);
    let query = Query {
        terms: vec!["alpha".into()],
        home: PathBuf::from("/nowhere"),
        ..Default::default()
    };
    assert_eq!(
        names(&search(&idx, &query, 10, &AtomicBool::new(false))),
        ["alpha-new.txt"]
    );
}

#[test]
fn matcher_odd_inputs() {
    let idx = sample();
    for s in ["a.b*", "🚀", &"x".repeat(300), "   ", ""] {
        let r = run(&idx, &q(&[s]));
        assert!(r.rows.is_empty(), "{s:?} should match nothing here");
    }
    // NFD accent in the query matches the folded (accentless) name.
    let mut b = IndexBuilder::new(PathBuf::from("/"));
    b.push(0, rec("café menu.pdf", false, 1, 0));
    let idx2 = Index::new(b.finish(), 0);
    let query = Query {
        terms: vec![index::fold("cafe\u{301}")],
        home: PathBuf::from("/x"),
        ..Default::default()
    };
    assert_eq!(names(&run(&idx2, &query)), ["café menu.pdf"]);
    // Empty query (no terms, no chips) returns nothing rather than everything.
    assert!(
        run(
            &idx,
            &Query {
                home: PathBuf::from("/x"),
                ..Default::default()
            }
        )
        .rows
        .is_empty()
    );
}

#[test]
fn cancel_stops_early() {
    let r = search(&sample(), &q(&["report"]), 10, &AtomicBool::new(true));
    assert!(r.rows.is_empty());
}

#[test]
#[ignore]
fn search_2m_under_100ms() {
    let mut b = IndexBuilder::new(PathBuf::from("/"));
    let mut dir = 0;
    for i in 0..2_000_000u32 {
        if i % 1000 == 0 {
            dir = b.push(0, rec(&format!("dir{i}"), true, 0, 0));
        } else {
            b.push(
                dir,
                rec(&format!("file{i}.txt"), false, i as u64, (i % 300) as u64),
            );
        }
    }
    let idx = Index::new(b.finish(), 0);
    let query = q(&["file1234"]);
    let _warm = search(&idx, &query, 200, &AtomicBool::new(false));
    let t = std::time::Instant::now();
    let r = search(&idx, &query, 200, &AtomicBool::new(false));
    let el = t.elapsed();
    eprintln!("2M search: {el:?}, {} hits", r.total);
    assert!(r.total > 0);
    assert!(el.as_millis() < 100, "{el:?}");
    let _ = Path::new("/");
}

#[test]
fn overlay_entry_under_private_found_when_index_root_is_there() {
    // An index rooted inside /private (e.g. a temp folder) must still return new files.
    let t = tempfile::TempDir::new().unwrap();
    let r = std::fs::canonicalize(t.path()).unwrap().join("r"); // /private/var/folders/…
    std::fs::create_dir_all(&r).unwrap();
    let (d, _) = scan(
        &ScanOptions {
            root: r.clone(),
            exclude: vec![],
            one_volume: true,
        },
        &ScanProgress::default(),
    )
    .unwrap();
    let mut idx = Index::new(d, 0);
    std::fs::write(r.join("fresh-gamma.txt"), "x").unwrap();
    idx.refresh_dir(&r);
    let query = Query {
        terms: vec!["gamma".into()],
        home: PathBuf::from("/Users/nobody"),
        ..Default::default()
    };
    assert_eq!(
        names(&search(&idx, &query, 10, &AtomicBool::new(false))),
        ["fresh-gamma.txt"]
    );
}

#[test]
fn recents_order_and_exclusions() {
    let idx = sample();
    let r = query::recents(&idx, Path::new("/Users/me"), 10, &AtomicBool::new(false));
    // Files only, newest first; nothing from /System, ~/Library, node_modules, app bundles or
    // hidden files.
    assert_eq!(
        names(&r),
        ["big report.pdf", "report.pdf", "Report", "old-report.txt"]
    );
    let r2 = query::recents(&idx, Path::new("/Users/me"), 2, &AtomicBool::new(false));
    assert_eq!(names(&r2), ["big report.pdf", "report.pdf"]);
    assert_eq!(r2.total, 4);
}

/// Overlay entries inside a package: a matching name is hidden (shown with system items), a
/// name that doesn't match never appears; the package check runs only for names that match.
#[test]
fn overlay_entries_inside_a_package() {
    let t = tempfile::TempDir::new().unwrap();
    let r = t.path().join("r");
    let contents = r.join("Big.app/Contents");
    std::fs::create_dir_all(&contents).unwrap();
    std::fs::write(contents.join("Info.plist"), "x").unwrap();
    let (d, _) = scan(
        &ScanOptions {
            root: r.clone(),
            exclude: vec![],
            one_volume: true,
        },
        &ScanProgress::default(),
    )
    .unwrap();
    let mut idx = Index::new(d, 0);
    std::fs::write(contents.join("needle-inside.plist"), "x").unwrap();
    std::fs::write(contents.join("other.plist"), "x").unwrap();
    std::fs::write(r.join("needle-outside.txt"), "x").unwrap();
    idx.refresh_dir(&contents);
    idx.refresh_dir(&r);
    let mut query = Query {
        terms: vec!["needle".into()],
        home: PathBuf::from("/nowhere"),
        ..Default::default()
    };
    let found = search(&idx, &query, 10, &AtomicBool::new(false));
    assert_eq!(names(&found), ["needle-outside.txt"]);
    assert_eq!(found.total, 1);
    query.include_system = true;
    let mut all = names(&search(&idx, &query, 10, &AtomicBool::new(false)));
    all.sort();
    assert_eq!(all, ["needle-inside.plist", "needle-outside.txt"]);
}

#[test]
fn left_out_folders_are_skipped_unless_searching_inside_them() {
    let idx = sample();
    let mut query = q(&["report"]);
    query.excluded = vec![PathBuf::from("/Users/me/Documents/reports")];
    let n = names(&run(&idx, &query));
    assert!(!n.contains(&"old-report.txt".to_string()), "{n:?}");
    assert!(n.contains(&"report.pdf".to_string()), "other folders still searched: {n:?}");
    // Searching inside the left-out folder (or the folder itself as scope) still finds it.
    query.scope = Some(PathBuf::from("/Users/me/Documents/reports"));
    assert_eq!(names(&run(&idx, &query)), vec!["old-report.txt"]);
    // Leaving out a whole parent hides everything under it.
    let mut parent = q(&["report"]);
    parent.excluded = vec![PathBuf::from("/Users/me/Documents")];
    let n = names(&run(&idx, &parent));
    assert!(n.iter().all(|x| !x.contains("report.pdf") && x != "old-report.txt"), "{n:?}");
}
