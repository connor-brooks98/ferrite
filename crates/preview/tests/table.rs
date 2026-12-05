use preview::{Cancel, table::csv_preview};
use preview::Error;
use std::sync::{Arc, atomic::AtomicBool};
use std::time::Instant;

const BUDGET: usize = 8 << 20;

fn run(content: &str, max: usize) -> preview::table::Table {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("t.csv");
    std::fs::write(&p, content).unwrap();
    let cancel: Cancel = Arc::new(AtomicBool::new(false));
    csv_preview(&p, b',', max, 200, BUDGET, &cancel).unwrap()
}

#[test]
fn csv_basic() {
    let t = run("a,b\n1,2\n3,4\n", 200);
    assert_eq!(t.header, ["a", "b"]);
    assert_eq!(t.rows.len(), 2);
    assert!(!t.truncated);
}

#[test]
fn csv_quoted_newline() {
    let t = run("a\n\"x\ny\"\n", 200);
    assert_eq!(t.rows, vec![vec!["x\ny".to_string()]]);
}

#[test]
fn csv_row_cap() {
    let mut s = String::from("n\n");
    for i in 0..1000 {
        s.push_str(&format!("{i}\n"));
    }
    let t = run(&s, 200);
    assert_eq!(t.rows.len(), 200);
    assert!(t.truncated);
}

#[test]
fn csv_ragged_rows_ok() {
    let t = run("a\nx\ny,z,w\n", 200);
    assert_eq!(t.rows.len(), 2);
    assert_eq!(t.rows[1].len(), 3);
}

#[test]
fn csv_invalid_utf8_lossy() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("t.csv");
    std::fs::write(&p, b"a\n\xff\xfe\n").unwrap();
    let cancel: Cancel = Arc::new(AtomicBool::new(false));
    let t = csv_preview(&p, b',', 10, 200, BUDGET, &cancel).unwrap();
    assert!(t.rows[0][0].contains('\u{FFFD}'));
}

fn cancel() -> Cancel {
    Arc::new(AtomicBool::new(false))
}

#[test]
fn csv_byte_budget_drops_the_cut_row() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("t.csv");
    let mut s = String::from("n\n");
    for i in 0..1000 {
        s.push_str(&format!("{i:04}\n"));
    }
    std::fs::write(&p, &s).unwrap();
    // "n\n" + 4 complete rows (5 bytes each) + 3 bytes of the fifth.
    let t = csv_preview(&p, b',', 200, 200, 2 + 4 * 5 + 3, &cancel()).unwrap();
    assert!(t.truncated);
    assert_eq!(t.rows, [["0000"], ["0001"], ["0002"], ["0003"]]);
    // A budget covering the whole file changes nothing.
    let t = csv_preview(&p, b',', 2000, 200, s.len(), &cancel()).unwrap();
    assert!(!t.truncated);
    assert_eq!(t.rows.len(), 1000);
}

#[test]
fn csv_huge_last_record_is_not_read_whole() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("t.csv");
    let mut s = b"a,b\n".to_vec();
    s.resize(s.len() + (20 << 20), b'x');
    std::fs::write(&p, &s).unwrap();
    let t0 = Instant::now();
    let t = csv_preview(&p, b',', 200, 200, 1 << 20, &cancel()).unwrap();
    let ms = t0.elapsed().as_millis();
    assert_eq!(t.header, ["a", "b"]);
    assert!(t.rows.is_empty());
    assert!(t.truncated);
    assert!(ms < 1000, "took {ms} ms");
}

#[test]
fn csv_header_over_budget_is_too_large() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("t.csv");
    std::fs::write(&p, vec![b'x'; 20 << 20]).unwrap();
    let t0 = Instant::now();
    let r = csv_preview(&p, b',', 200, 200, 1 << 20, &cancel());
    assert!(matches!(r, Err(Error::TooLarge)), "{r:?}");
    assert!(t0.elapsed().as_millis() < 1000);
}
