use fs_core::Kind;
use query::{Chip, DateField, parse};
use std::path::PathBuf;

/// 2026-11-30 12:00 local, a Monday; local time = UTC for these tests.
const NOW: i64 = 1_796_040_000;
const TZ: i32 = 0;

fn home() -> PathBuf {
    PathBuf::from("/Users/me")
}

fn ymd(y: i64, m: i64, d: i64) -> i64 {
    query::days_from_civil(y, m, d) * 86_400
}

fn p(s: &str) -> query::Query {
    parse(s, NOW, TZ, &home())
}

#[test]
fn now_constant_is_the_monday() {
    assert_eq!(ymd(2026, 11, 30) + 12 * 3600, NOW);
}

#[test]
fn pdfs_over_5_mb() {
    let q = p("pdfs over 5 mb");
    assert_eq!(
        q.chips,
        vec![Chip::Kind(Kind::Pdf), Chip::SizeOver(5_000_000)]
    );
    assert!(q.terms.is_empty());
}

#[test]
fn invoice_from_last_week() {
    let q = p("invoice from last week");
    assert_eq!(q.terms, vec!["invoice"]);
    assert_eq!(
        q.chips,
        vec![Chip::Date {
            field: DateField::Modified,
            range: (ymd(2026, 11, 23), ymd(2026, 11, 30))
        }]
    );
}

#[test]
fn images_in_downloads() {
    let q = p("images in downloads");
    assert_eq!(
        q.chips,
        vec![
            Chip::Kind(Kind::Image),
            Chip::Within(home().join("Downloads"))
        ]
    );
}

#[test]
fn extensions() {
    for s in ["budget .xlsx", "ext:xlsx budget"] {
        let q = p(s);
        assert_eq!(q.chips, vec![Chip::Ext("xlsx".into())], "{s}");
        assert_eq!(q.terms, vec!["budget"], "{s}");
    }
}

#[test]
fn sizes() {
    assert_eq!(
        p("between 10 and 50 mb").chips,
        vec![Chip::SizeBetween(10_000_000, 50_000_000)]
    );
    assert_eq!(p("under 100kb").chips, vec![Chip::SizeUnder(100_000)]);
    assert_eq!(
        p("larger than 1gb").chips,
        vec![Chip::SizeOver(1_000_000_000)]
    );
    assert_eq!(
        p("smaller than 2.5 mb").chips,
        vec![Chip::SizeUnder(2_500_000)]
    );
}

#[test]
fn dates() {
    assert_eq!(
        p("added today").chips,
        vec![Chip::Date {
            field: DateField::Added,
            range: (ymd(2026, 11, 30), ymd(2026, 12, 1))
        }]
    );
    assert_eq!(
        p("created in august").chips,
        vec![Chip::Date {
            field: DateField::Created,
            range: (ymd(2026, 8, 1), ymd(2026, 9, 1))
        }]
    );
    assert_eq!(
        p("before 2025").chips,
        vec![Chip::Date {
            field: DateField::Modified,
            range: (i64::MIN, ymd(2025, 1, 1))
        }]
    );
    assert_eq!(
        p("yesterday").chips,
        vec![Chip::Date {
            field: DateField::Modified,
            range: (ymd(2026, 11, 29), ymd(2026, 11, 30))
        }]
    );
    assert_eq!(
        p("last 30 days").chips,
        vec![Chip::Date {
            field: DateField::Modified,
            range: (NOW - 30 * 86_400, i64::MAX)
        }]
    );
    // A month later in the year than now means last year's.
    assert_eq!(
        p("in december").chips,
        vec![Chip::Date {
            field: DateField::Modified,
            range: (ymd(2025, 12, 1), ymd(2026, 1, 1))
        }]
    );
}

#[test]
fn source_and_tag() {
    assert_eq!(
        p("from github.com").chips,
        vec![Chip::Source("github.com".into())]
    );
    assert_eq!(p("tag:red notes").chips, vec![Chip::Tag("Red".into())]);
    assert_eq!(p("tag:red notes").terms, vec!["notes"]);
}

#[test]
fn bare_year_stays_a_term() {
    let q = p("report 2024");
    assert_eq!(q.terms, vec!["report", "2024"]);
    assert!(q.chips.is_empty());
}

#[test]
fn chip_labels_and_removal() {
    let mut q = p("pdfs over 5 mb invoice");
    assert_eq!(
        q.chips.iter().map(Chip::label).collect::<Vec<_>>(),
        ["PDF", "> 5 MB"]
    );
    q.remove_chip(0);
    assert_eq!(q.chips, vec![Chip::SizeOver(5_000_000)]);
    assert_eq!(q.terms, vec!["invoice"]);
}

#[test]
fn downloads_from_today_means_added_today_in_downloads() {
    let today = (ymd(2026, 11, 30), ymd(2026, 12, 1));
    let q = p("downloads from today");
    assert!(q.terms.is_empty(), "{:?}", q.terms);
    assert_eq!(
        q.chips,
        vec![
            Chip::Within(home().join("Downloads")),
            Chip::Date {
                field: DateField::Added,
                range: today
            }
        ]
    );
    // Same with the place last, and for the Desktop.
    assert_eq!(
        p("today in downloads").chips,
        vec![
            Chip::Date {
                field: DateField::Added,
                range: today
            },
            Chip::Within(home().join("Downloads"))
        ]
    );
    assert_eq!(
        p("desktop yesterday").chips[0],
        Chip::Within(home().join("Desktop"))
    );
    // An explicit field wins; outside Downloads, dates still mean modified.
    assert_eq!(
        p("modified today in downloads").chips[0],
        Chip::Date {
            field: DateField::Modified,
            range: today
        }
    );
    assert_eq!(
        p("invoice from today").chips,
        vec![Chip::Date {
            field: DateField::Modified,
            range: today
        }]
    );
    // "documents" stays a kind word.
    assert_eq!(p("documents").chips, vec![Chip::Kind(Kind::Document)]);
}
