//! Regressions from the M2 final review.
use fs_core::{EntryFlags, Kind};
use index::{Index, IndexBuilder, IndexData, Record};
use query::{Query, search};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

fn rec(name: &str, flags: EntryFlags) -> Record {
    Record {
        name: name.into(),
        flags,
        kind: Kind::Other,
        size: 1,
        alloc_size: 1,
        mtime: None,
        ctime: None,
        added: None,
    }
}

#[test]
fn package_contents_leak_across_chunk_boundary() {
    let mut b = IndexBuilder::new(PathBuf::from("/"));
    let mut pkg = EntryFlags::DIR;
    pkg.insert(EntryFlags::PACKAGE);
    let app = b.push(0, rec("Big.app", pkg));
    let contents = b.push(app, rec("Contents", EntryFlags::DIR));
    for i in 0..150_000 {
        b.push(
            contents,
            rec(&format!("needle{i}.plist"), EntryFlags::empty()),
        );
    }
    let idx: Index<IndexData> = Index::new(b.finish(), 1_700_000_000);
    let q = Query {
        terms: vec!["needle".into()],
        home: PathBuf::from("/Users/me"),
        ..Default::default()
    };
    let r = search(&idx, &q, 10, &AtomicBool::new(false));
    assert_eq!(
        r.total,
        0,
        "bundle contents must be hidden by default, got {} hits e.g. {:?}",
        r.total,
        r.rows.first().map(|e| e.path.clone())
    );
}

#[test]
fn recents_only_lists_home() {
    let mut b = IndexBuilder::new(PathBuf::from("/"));
    let users = b.push(0, rec("Users", EntryFlags::DIR));
    let me = b.push(users, rec("me", EntryFlags::DIR));
    b.push(me, rec("mine.txt", EntryFlags::empty()));
    let apps = b.push(0, rec("Applications", EntryFlags::DIR));
    b.push(apps, rec("outside.txt", EntryFlags::empty()));
    let idx: Index<IndexData> = Index::new(b.finish(), 1_700_000_000);
    let r = query::recents(
        &idx,
        std::path::Path::new("/Users/me"),
        10,
        &AtomicBool::new(false),
    );
    let names: Vec<String> = r.rows.iter().map(|e| e.name.clone()).collect();
    assert_eq!(names, ["mine.txt"]);
}

#[test]
fn source_chip_without_scope_searches_downloads_and_desktop() {
    let q = query::parse("from github.com", 0, 0, std::path::Path::new("/Users/me"));
    assert_eq!(
        query::effective_scopes(&q),
        vec![
            PathBuf::from("/Users/me/Downloads"),
            PathBuf::from("/Users/me/Desktop")
        ]
    );
    let mut scoped = q.clone();
    scoped.scope = Some(PathBuf::from("/Users/me/Projects"));
    assert_eq!(
        query::effective_scopes(&scoped),
        vec![PathBuf::from("/Users/me/Projects")]
    );
    assert!(
        query::effective_scopes(&query::parse(
            "invoice",
            0,
            0,
            std::path::Path::new("/Users/me")
        ))
        .is_empty()
    );
}

#[test]
fn tag_only_query_is_flagged_for_spotlight() {
    let home = std::path::Path::new("/Users/me");
    assert_eq!(
        query::spotlight_tag(&query::parse("tag:red", 0, 0, home)),
        Some("Red".to_string())
    );
    assert_eq!(
        query::spotlight_tag(&query::parse("tag:red notes", 0, 0, home)),
        None
    );
}
