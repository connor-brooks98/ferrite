//! CSV, archive and font renderers. Like `tests/apple.rs`, this target has `harness = false`:
//! `main` creates an NSApplication that can never activate (Prohibited policy), never orders a
//! window front, and runs each check on the main thread.

use objc2::rc::{Retained, Weak};
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSFont, NSFontAttributeName, NSLineBreakMode,
    NSOutlineView, NSTableView, NSTextField, NSTextView, NSView,
};
use objc2_foundation::MainThreadMarker;
use preview::{ArchiveFormat, Cancel, Kind};
use preview_ui::{Facts, Prepared, Purpose, Request, pick, prepare_guarded};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

fn live() -> Cancel {
    Arc::new(AtomicBool::new(false))
}

fn request(path: &Path, kind: Kind, purpose: Purpose) -> Request {
    Request {
        path: path.to_path_buf(),
        kind,
        purpose,
        size: (600.0, 400.0),
        dark: false,
    }
}

fn prepare(req: &Request) -> Box<dyn Prepared> {
    match prepare_guarded(pick(&req.kind, req.purpose), req, &live()) {
        Ok(p) => p,
        Err(e) => panic!("prepare failed for {}: {e:?}", req.path.display()),
    }
}

fn fact<'a>(facts: &'a Facts, label: &str) -> Option<&'a str> {
    facts
        .0
        .iter()
        .find(|(l, _)| l == label)
        .map(|(_, v)| v.as_str())
}

fn descendants(v: &Retained<NSView>) -> Vec<Retained<NSView>> {
    let mut out = vec![v.clone()];
    for s in v.subviews().iter() {
        out.extend(descendants(&s));
    }
    out
}

fn find<T: objc2::DowncastTarget>(v: &Retained<NSView>) -> Option<Retained<T>> {
    descendants(v).into_iter().find_map(|d| {
        let any: Retained<AnyObject> = d.into();
        any.downcast::<T>().ok()
    })
}

struct Dir(tempfile::TempDir);
impl Dir {
    fn new() -> Self {
        Dir(tempfile::tempdir().unwrap())
    }
    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let p = self.0.path().join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }
}

fn csv_view(path: &Path, purpose: Purpose) -> (Facts, Retained<NSView>) {
    let p = prepare(&request(path, Kind::Csv(b','), purpose));
    let facts = p.facts();
    let mtm = MainThreadMarker::new().unwrap();
    (facts, p.into_view(mtm))
}

fn table(v: &Retained<NSView>) -> Retained<NSTableView> {
    find::<NSTableView>(v).expect("table view")
}

fn cell(t: &NSTableView, col: isize, row: isize) -> Retained<NSTextField> {
    let v = t
        .viewAtColumn_row_makeIfNecessary(col, row, true)
        .expect("cell view");
    let any: Retained<AnyObject> = v.into();
    any.downcast::<NSTextField>().expect("text field cell")
}

fn zip_file(d: &Dir, name: &str, entries: &[&str]) -> PathBuf {
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let o = zip::write::SimpleFileOptions::default();
    for e in entries {
        if e.ends_with('/') {
            w.add_directory(*e, o).unwrap();
        } else {
            w.start_file(*e, o).unwrap();
            w.write_all(b"hello").unwrap();
        }
    }
    d.write(name, &w.finish().unwrap().into_inner())
}

fn outline(v: &Retained<NSView>) -> Retained<NSOutlineView> {
    find::<NSOutlineView>(v).expect("outline view")
}

fn system_font() -> PathBuf {
    let preferred = Path::new("/System/Library/Fonts/Supplemental/Arial.ttf");
    if preferred.exists() {
        return preferred.into();
    }
    std::fs::read_dir("/System/Library/Fonts")
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| p.extension().is_some_and(|x| x == "ttf"))
        .expect("a system .ttf font")
}

fn text_of(v: &Retained<NSView>) -> String {
    let tv = find::<NSTextView>(v).expect("text view");
    tv.string().to_string()
}

// ---- checks ----

fn csv_columns_match_header(mtm: MainThreadMarker) {
    let d = Dir::new();
    let p = d.write(
        "people.csv",
        b"name,age,city\nAda,36,London\nAlan,41,Wilmslow\n",
    );
    assert_eq!(pick(&Kind::Csv(b','), Purpose::Pane).name(), "csv");
    let (facts, v) = csv_view(&p, Purpose::Pane);
    let t = table(&v);
    let titles: Vec<String> = t
        .tableColumns()
        .iter()
        .map(|c| c.title().to_string())
        .collect();
    assert_eq!(titles, ["name", "age", "city"]);
    assert_eq!(t.numberOfRows(), 2);
    assert_eq!(cell(&t, 2, 1).stringValue().to_string(), "Wilmslow");
    assert_eq!(fact(&facts, "Table"), Some("2 rows × 3 columns"));
    let _ = mtm;
}

fn csv_truncation_and_ragged_rows(_: MainThreadMarker) {
    let d = Dir::new();
    let mut s = String::from("a,b\n");
    for i in 0..250 {
        s.push_str(&format!("{i},x\n"));
    }
    s.push_str("1,2,3\n");
    let p = d.write("long.csv", s.as_bytes());
    let (facts, v) = csv_view(&p, Purpose::Pane);
    let t = table(&v);
    assert_eq!(t.numberOfRows(), 200);
    assert_eq!(fact(&facts, "Table"), Some("First 200 rows × 2 columns"));

    let (facts, v) = csv_view(&p, Purpose::Viewer);
    let t = table(&v);
    assert_eq!(t.numberOfRows(), 251);
    // The ragged last row adds an untitled third column.
    assert_eq!(t.tableColumns().len(), 3);
    assert_eq!(fact(&facts, "Table"), Some("251 rows × 3 columns"));
    // Short rows show empty cells.
    assert_eq!(cell(&t, 2, 0).stringValue().to_string(), "");
}

fn long_cell_truncates(_: MainThreadMarker) {
    let d = Dir::new();
    let long = "x".repeat(500);
    let p = d.write("wide.csv", format!("h1,h2\n{long},short\n").as_bytes());
    let (_, v) = csv_view(&p, Purpose::Pane);
    let t = table(&v);
    let f = cell(&t, 0, 0);
    assert_eq!(f.stringValue().to_string(), long);
    assert_eq!(f.lineBreakMode(), NSLineBreakMode::ByTruncatingTail);
    assert!(f.usesSingleLineMode());
    assert_eq!(f.maximumNumberOfLines(), 1);
    let width = t.tableColumns().objectAtIndex(0).width();
    assert!(width <= 300.0, "column width {width} capped at 300 pt");
    assert!(width > t.tableColumns().objectAtIndex(1).width());
}

fn wide_rows_are_capped(_: MainThreadMarker) {
    let d = Dir::new();
    let wide: Vec<String> = (0..20_000).map(|i| i.to_string()).collect();
    let giant = "y".repeat(5_000);
    let p = d.write(
        "wide.csv",
        format!("a,b\n{}\n{giant},z\n", wide.join(",")).as_bytes(),
    );
    let prepared = prepare(&request(&p, Kind::Csv(b','), Purpose::Viewer));
    assert_eq!(
        fact(&prepared.facts(), "Table"),
        Some("2 rows × first 200 of 20,000 columns")
    );
    let t0 = Instant::now();
    let v = prepared.into_view(MainThreadMarker::new().unwrap());
    v.layoutSubtreeIfNeeded();
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!("    csv 20,000-field row into_view: {ms:.1} ms");
    let t = table(&v);
    assert_eq!(t.tableColumns().len(), 200);
    assert_eq!(cell(&t, 199, 0).stringValue().to_string(), "199");
    // Cell text kept for display is capped too.
    assert_eq!(
        cell(&t, 0, 1).stringValue().to_string().chars().count(),
        1_000
    );
    let limit = if cfg!(debug_assertions) { 400.0 } else { 100.0 };
    assert!(ms < limit, "into_view took {ms:.1} ms (limit {limit} ms)");
}

fn archive_tree_nests(_: MainThreadMarker) {
    let d = Dir::new();
    let p = zip_file(&d, "a.zip", &["a/b.txt", "a/c.txt"]);
    let kind = Kind::Archive(ArchiveFormat::Zip);
    assert_eq!(pick(&kind, Purpose::Pane).name(), "archive");
    let prepared = prepare(&request(&p, kind, Purpose::Pane));
    let facts = prepared.facts();
    let v = prepared.into_view(MainThreadMarker::new().unwrap());
    let o = outline(&v);
    let titles: Vec<String> = o
        .tableColumns()
        .iter()
        .map(|c| c.title().to_string())
        .collect();
    assert_eq!(titles, ["Name", "Size", "Date Modified"]);
    // SAFETY: items come from the outline view's own data source.
    unsafe {
        assert_eq!(o.numberOfChildrenOfItem(None), 1);
        let a = o.child_ofItem(0, None).expect("top-level item");
        assert!(o.isExpandable(Some(&a)));
        assert_eq!(o.numberOfChildrenOfItem(Some(&a)), 2);
    }
    let name = cell(&o, 0, 0);
    assert_eq!(name.stringValue().to_string(), "a");
    assert_eq!(name.lineBreakMode(), NSLineBreakMode::ByTruncatingMiddle);
    assert!(name.usesSingleLineMode());
    assert_eq!(fact(&facts, "Entries"), Some("2"));
    assert_eq!(fact(&facts, "Uncompressed"), Some("10 bytes"));
}

fn views_release_their_data(_: MainThreadMarker) {
    let d = Dir::new();
    let csv = d.write("t.csv", b"a,b\n1,2\n");
    let zip = zip_file(&d, "t.zip", &["x/y.txt"]);
    let (tw, ow) = objc2::rc::autoreleasepool(|_| {
        let (_, v) = csv_view(&csv, Purpose::Pane);
        let t = table(&v);
        let _ = cell(&t, 0, 0);
        let p = prepare(&request(
            &zip,
            Kind::Archive(ArchiveFormat::Zip),
            Purpose::Pane,
        ));
        let v2 = p.into_view(MainThreadMarker::new().unwrap());
        let o = outline(&v2);
        // SAFETY: items come from the outline view's own data source.
        unsafe { o.expandItem(o.child_ofItem(0, None).as_deref()) };
        let _ = cell(&o, 0, 1);
        // SAFETY: plain getters.
        let (ts, os) = unsafe { (t.dataSource(), o.dataSource()) };
        let tw = Weak::from_retained(&ts.expect("CSV data source"));
        let ow = Weak::from_retained(&os.expect("archive data source"));
        (tw, ow)
    });
    assert!(
        tw.load().is_none(),
        "CSV data source released with its view"
    );
    assert!(
        ow.load().is_none(),
        "archive data source released with its view"
    );
}

fn font_shows_name_and_sample(_: MainThreadMarker) {
    let path = system_font();
    assert_eq!(pick(&Kind::Font, Purpose::Pane).name(), "font");
    let p = prepare(&request(&path, Kind::Font, Purpose::Pane));
    let facts = p.facts();
    let v = p.into_view(MainThreadMarker::new().unwrap());
    let family = fact(&facts, "Family").expect("family").to_string();
    assert!(!family.is_empty());
    assert!(fact(&facts, "Style").is_some());
    let glyphs: usize = fact(&facts, "Glyphs")
        .expect("glyphs")
        .replace(',', "")
        .parse()
        .unwrap();
    assert!(glyphs > 0);
    let text = text_of(&v);
    assert!(text.contains(&family), "{text:?}");
    assert!(text.contains("The quick brown fox jumps over the lazy dog"));
    assert!(!text.contains("ABCDEFGHIJKLMNOPQRSTUVWXYZ"));
    // The sample is set in the file's own font, at 24 pt.
    let tv = find::<NSTextView>(&v).unwrap();
    // SAFETY: plain getter.
    let storage = unsafe { tv.textStorage() }.unwrap();
    let at = text[..text.find("The quick").unwrap()]
        .encode_utf16()
        .count();
    // SAFETY: index within the text; null range pointer.
    let f = unsafe {
        storage.attribute_atIndex_effectiveRange(NSFontAttributeName, at, std::ptr::null_mut())
    }
    .and_then(|f| f.downcast::<NSFont>().ok())
    .expect("font attribute");
    assert_eq!(f.familyName().map(|n| n.to_string()), Some(family.clone()));
    assert_eq!(f.pointSize(), 24.0);

    let p = prepare(&request(&path, Kind::Font, Purpose::Viewer));
    let v = p.into_view(MainThreadMarker::new().unwrap());
    let text = text_of(&v);
    for s in [
        "The quick brown fox",
        "ABCDEFGHIJKLMNOPQRSTUVWXYZ",
        "abcdefghijklmnopqrstuvwxyz",
        "0123456789",
    ] {
        assert!(text.contains(s), "viewer shows {s:?}");
    }
    // The character grid lists covered characters beyond the alphabet lines.
    assert!(text.contains("&\t"), "grid present");
    // Invisible format characters (bidi controls, zero-width marks) are not grid cells.
    for c in ['\u{200B}', '\u{202E}', '\u{2066}', '\u{FEFF}', '\u{AD}'] {
        assert!(!text.contains(c), "grid skips {c:?}");
    }
}

fn corrupt_font_fails(_: MainThreadMarker) {
    let d = Dir::new();
    let p = d.write("bad.ttf", b"this is not a font at all");
    let r = prepare_guarded(
        pick(&Kind::Font, Purpose::Pane),
        &request(&p, Kind::Font, Purpose::Pane),
        &live(),
    );
    assert!(matches!(r, Err(ref e) if !e.is_empty()));
}

fn csv_viewer_10k_rows_into_view_is_fast(_: MainThreadMarker) {
    let d = Dir::new();
    let mut s = String::new();
    let header: Vec<String> = (0..20).map(|c| format!("column {c}")).collect();
    s.push_str(&header.join(","));
    s.push('\n');
    for r in 0..10_000 {
        let row: Vec<String> = (0..20).map(|c| format!("value {r}-{c}")).collect();
        s.push_str(&row.join(","));
        s.push('\n');
    }
    let p = d.write("big.csv", s.as_bytes());
    let prepared = prepare(&request(&p, Kind::Csv(b','), Purpose::Viewer));
    let t0 = Instant::now();
    let v = prepared.into_view(MainThreadMarker::new().unwrap());
    v.layoutSubtreeIfNeeded();
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!("    csv 10,000 × 20 viewer into_view: {ms:.1} ms");
    let limit = if cfg!(debug_assertions) { 400.0 } else { 100.0 };
    assert!(ms < limit, "into_view took {ms:.1} ms (limit {limit} ms)");
    assert_eq!(table(&v).numberOfRows(), 10_000);
}

fn archive_100k_entries_into_view_is_fast(_: MainThreadMarker) {
    let d = Dir::new();
    let names: Vec<String> = (0..100_000)
        .map(|i| format!("dir{}/file{i}.txt", i % 10))
        .chain((0..10).map(|i| format!("flat{i}.txt")))
        .collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let p = zip_file(&d, "big.zip", &refs);
    let prepared = prepare(&request(
        &p,
        Kind::Archive(ArchiveFormat::Zip),
        Purpose::Viewer,
    ));
    let facts = prepared.facts();
    assert_eq!(fact(&facts, "Entries"), Some("First 100,000"));
    let t0 = Instant::now();
    let v = prepared.into_view(MainThreadMarker::new().unwrap());
    v.layoutSubtreeIfNeeded();
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!("    archive 100,000 entries viewer into_view: {ms:.1} ms");
    let o = outline(&v);
    // SAFETY: items come from the outline view's own data source.
    unsafe {
        assert_eq!(o.numberOfChildrenOfItem(None), 10);
    }
    let limit = if cfg!(debug_assertions) { 400.0 } else { 100.0 };
    assert!(ms < limit, "into_view took {ms:.1} ms (limit {limit} ms)");

    // A flat archive: 100,000 top-level rows.
    let flat: Vec<String> = (0..100_000).map(|i| format!("file{i}.txt")).collect();
    let refs: Vec<&str> = flat.iter().map(String::as_str).collect();
    let p = zip_file(&d, "flat.zip", &refs);
    let prepared = prepare(&request(
        &p,
        Kind::Archive(ArchiveFormat::Zip),
        Purpose::Viewer,
    ));
    let t0 = Instant::now();
    let v = prepared.into_view(MainThreadMarker::new().unwrap());
    v.layoutSubtreeIfNeeded();
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!("    flat archive 100,000 entries viewer into_view: {ms:.1} ms");
    assert!(
        ms < limit,
        "flat into_view took {ms:.1} ms (limit {limit} ms)"
    );
    assert_eq!(outline(&v).numberOfRows(), 100_000);
}

fn main() {
    let mtm = MainThreadMarker::new().expect("harness = false: main runs on the main thread");
    // Never activates, never shows a Dock icon, never orders a window front.
    NSApplication::sharedApplication(mtm)
        .setActivationPolicy(NSApplicationActivationPolicy::Prohibited);

    type Check = fn(MainThreadMarker);
    let tests: &[(&str, Check)] = &[
        ("csv_columns_match_header", csv_columns_match_header),
        (
            "csv_truncation_and_ragged_rows",
            csv_truncation_and_ragged_rows,
        ),
        ("long_cell_truncates", long_cell_truncates),
        ("wide_rows_are_capped", wide_rows_are_capped),
        ("archive_tree_nests", archive_tree_nests),
        ("views_release_their_data", views_release_their_data),
        ("font_shows_name_and_sample", font_shows_name_and_sample),
        ("corrupt_font_fails", corrupt_font_fails),
        (
            "csv_viewer_10k_rows_into_view_is_fast",
            csv_viewer_10k_rows_into_view_is_fast,
        ),
        (
            "archive_100k_entries_into_view_is_fast",
            archive_100k_entries_into_view_is_fast,
        ),
    ];
    let filters: Vec<String> = std::env::args()
        .skip(1)
        .filter(|a| !a.starts_with('-'))
        .collect();
    let mut failed = Vec::new();
    let mut ran = 0;
    for (name, f) in tests {
        if !filters.is_empty() && !filters.iter().any(|fl| name.contains(fl.as_str())) {
            continue;
        }
        ran += 1;
        let ok = std::panic::catch_unwind(|| objc2::rc::autoreleasepool(|_| f(mtm))).is_ok();
        println!("test {name} ... {}", if ok { "ok" } else { "FAILED" });
        if !ok {
            failed.push(*name);
        }
    }
    println!(
        "\ntest result: {}. {} passed; {} failed",
        if failed.is_empty() { "ok" } else { "FAILED" },
        ran - failed.len(),
        failed.len()
    );
    if !failed.is_empty() {
        std::process::exit(1);
    }
}
