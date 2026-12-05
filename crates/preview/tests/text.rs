use preview::text::*;
use preview::{Cancel, Error};
use std::io::Write;
use std::sync::{Arc, atomic::AtomicBool};

fn nc() -> Cancel {
    Arc::new(AtomicBool::new(false))
}

fn write(bytes: &[u8]) -> tempfile::NamedTempFile {
    let mut f = tempfile::NamedTempFile::new().unwrap();
    f.write_all(bytes).unwrap();
    f
}

#[test]
fn utf8_and_bom() {
    let mut b = vec![0xEF, 0xBB, 0xBF];
    b.extend("héllo".as_bytes());
    let f = write(&b);
    let d = read_text(f.path(), 1 << 20, &nc()).unwrap();
    assert_eq!(d.text, "héllo");
    assert_eq!(d.encoding, "UTF-8");
    assert!(!d.truncated);
}

#[test]
fn utf16le_bom() {
    let mut b = vec![0xFF, 0xFE];
    for u in "hi".encode_utf16() {
        b.extend(u.to_le_bytes());
    }
    let f = write(&b);
    let d = read_text(f.path(), 1 << 20, &nc()).unwrap();
    assert_eq!(d.text, "hi");
    assert_eq!(d.encoding, "UTF-16LE");
}

#[test]
fn utf16be_bom() {
    let mut b = vec![0xFE, 0xFF];
    for u in "hi".encode_utf16() {
        b.extend(u.to_be_bytes());
    }
    let d = decode_utf(&b).unwrap();
    assert_eq!(d, ("hi".to_string(), "UTF-16BE"));
}

#[test]
fn truncates_at_limit() {
    let f = write("é".repeat(1_500_000).as_bytes()); // 3 MB, 2-byte chars
    let d = read_text(f.path(), 1 << 20, &nc()).unwrap();
    assert!(d.truncated);
    assert!(d.text.len() <= 1_048_576);
    assert!(d.text.chars().all(|c| c == 'é'));
}

#[test]
fn truncates_inside_a_character() {
    // An odd limit cuts the last 2-byte character in half: it is dropped, nothing else is.
    let f = write("é".repeat(1_500_000).as_bytes());
    let d = read_text(f.path(), (1 << 20) - 1, &nc()).unwrap();
    assert!(d.truncated);
    assert_eq!(d.text.len(), (1 << 20) - 2);
    assert!(d.text.chars().all(|c| c == 'é'));
}

#[test]
fn bom_and_truncation() {
    // BOM (3 bytes) + 2-byte characters, cut at an even limit: 3 + 2k + 1 lands mid-character.
    let mut b = vec![0xEF, 0xBB, 0xBF];
    b.extend("é".repeat(100).as_bytes());
    let f = write(&b);
    let d = read_text(f.path(), 50, &nc()).unwrap();
    assert!(d.truncated);
    assert_eq!(d.encoding, "UTF-8");
    assert_eq!(d.text, "é".repeat(23));
}

#[test]
fn latin1_is_unsupported() {
    let f = write(&[0x63, 0x61, 0x66, 0xE9]);
    assert!(matches!(
        read_text(f.path(), 1 << 20, &nc()),
        Err(Error::Unsupported)
    ));
}

#[test]
fn huge_single_line_json() {
    let mut f = tempfile::NamedTempFile::new().unwrap();
    f.write_all(b"[").unwrap();
    let chunk = "1234567890,".repeat(100_000);
    for _ in 0..19 {
        f.write_all(chunk.as_bytes()).unwrap();
    }
    f.write_all(b"0]").unwrap();
    let t = std::time::Instant::now();
    let d = read_text(f.path(), 1 << 20, &nc()).unwrap();
    assert!(t.elapsed().as_secs_f64() < 1.0);
    assert!(d.truncated);
    assert!(d.text.len() <= 1 << 20);
}

#[test]
fn pretty_json_formats() {
    assert_eq!(
        pretty_json("{\"a\":1}"),
        Some("{\n  \"a\": 1\n}".to_string())
    );
    assert_eq!(pretty_json("{nope"), None);
}

fn sample(syn: &str) -> &'static str {
    match syn {
        "ts" => "const x: number = 1;",
        "toml" => "[package]\nname = \"x\"",
        "swift" => "func f() { let x = 1 }",
        "kt" => "fun main() { val x = 1 }",
        _ => "",
    }
}

#[test]
fn highlight_rust_has_keyword_span() {
    let s = highlight("fn main() {}", "rs", Theme::Light, 1000, &nc());
    assert!(s.iter().any(|s| s.range.start == 0 && s.range.end >= 2));
    let end = "fn main() {}".len();
    assert!(s.iter().all(|s| s.range.end <= end));
}

#[test]
fn highlight_extras_present() {
    for syn in ["ts", "toml", "swift", "kt"] {
        let t = sample(syn);
        let s = highlight(t, syn, Theme::Dark, 1000, &nc());
        assert!(!s.is_empty(), "{syn}");
    }
}

#[test]
fn highlight_aliases_resolve() {
    let y = highlight("key: value\n", "yml", Theme::Light, 100, &nc());
    assert!(!y.is_empty(), "yml");
    let m = highlight("all:\n\techo hi\n", "make", Theme::Light, 100, &nc());
    assert!(!m.is_empty(), "make");
    for t in ["htm", "zsh"] {
        let s = highlight(
            "<a href=\"x\">y</a>\necho \"hi\"\n",
            t,
            Theme::Light,
            100,
            &nc(),
        );
        assert!(!s.is_empty(), "{t}");
    }
}

#[test]
fn highlight_unknown_is_empty() {
    assert!(highlight("hello", "zzz", Theme::Light, 100, &nc()).is_empty());
}

#[test]
fn highlight_respects_max_lines_and_cancel() {
    let text = "fn a() {}\nfn b() {}\nfn c() {}\n";
    let s = highlight(text, "rs", Theme::Light, 1, &nc());
    assert!(s.iter().all(|s| s.range.end <= 10));
    let c: Cancel = Arc::new(AtomicBool::new(true));
    assert!(highlight(text, "rs", Theme::Light, 100, &c).is_empty());
}

#[test]
fn utf16_expansion_sets_truncated() {
    // 450k CJK chars: 900 KB as UTF-16 (under the limit), 1.35 MB as UTF-8.
    let mut b = vec![0xFF, 0xFE];
    for u in "漢".repeat(450_000).encode_utf16() {
        b.extend(u.to_le_bytes());
    }
    assert!(b.len() < 1 << 20);
    let f = write(&b);
    let d = read_text(f.path(), 1 << 20, &nc()).unwrap();
    assert!(d.truncated);
    assert!(d.text.len() <= 1 << 20);
}

#[test]
fn pretty_json_preserves_order_and_numbers() {
    assert_eq!(
        pretty_json("{\"b\":1,\"a\":2}"),
        Some("{\n  \"b\": 1,\n  \"a\": 2\n}".to_string())
    );
    let out = pretty_json("[12345678901234567890123]").unwrap();
    assert!(out.contains("12345678901234567890123"));
}

#[test]
fn highlight_skips_huge_line_quickly() {
    let long = format!("let s = \"{}\";", "x".repeat(1 << 20));
    let text = format!("fn a() {{}}\n{long}\nfn b() {{}}\n");
    let t = std::time::Instant::now();
    let s = highlight(&text, "rs", Theme::Light, 100, &nc());
    assert!(t.elapsed().as_secs_f64() < 1.0);
    assert!(s.iter().any(|s| s.range.start == 0));
    let second = 10 + long.len() + 1;
    assert!(
        s.iter()
            .all(|s| s.range.end <= 10 || s.range.start >= second)
    );
    assert!(s.iter().any(|s| s.range.start >= second));
}
