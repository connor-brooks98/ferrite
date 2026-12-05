use preview::{ArchiveFormat::*, Kind::*, MeshFormat::*, *};
use std::path::Path;

fn d(name: &str, head: &[u8]) -> Kind {
    detect(Path::new(name), head)
}

#[test]
fn ext_mapping() {
    assert_eq!(d("a.md", b"# hi"), Markdown);
    assert_eq!(d("a.markdown", b"# hi"), Markdown);
    assert_eq!(d("a.rs", b"fn main() {}"), Code("rs".into()));
    assert_eq!(d("a.json", b"{}"), Json);
    assert_eq!(d("a.csv", b"a,b\n"), Csv(b','));
    assert_eq!(d("a.tsv", b"a\tb\n"), Csv(b'\t'));
    assert_eq!(d("a.heic", b"\0\0\0\x18ftypheic"), Image);
    assert_eq!(d("a.svg", b"<svg/>"), Svg);
    assert_eq!(d("a.pdf", b"%PDF-1.4"), Pdf);
    for e in ["docx", "pptx", "xlsx", "doc"] {
        assert_eq!(d(&format!("a.{e}"), b"PK\x03\x04\0\0"), Office, "{e}");
    }
    assert_eq!(d("a.pages", b"PK\x03\x04\0\0"), IWork);
    assert_eq!(d("a.mp4", b"\0\0\0\x18ftypmp42"), Media);
    assert_eq!(d("a.mp3", b"ID3\x03\0\0"), Media);
    assert_eq!(d("a.stl", b"solid x\n"), Mesh(Stl));
    assert_eq!(d("a.3mf", b"PK\x03\x04\0\0"), Mesh(ThreeMf));
    assert_eq!(d("a.glb", b"glTF\x02\0\0\0"), Mesh(Gltf));
    assert_eq!(d("a.usdz", b"PK\x03\x04\0\0"), Usdz);
    assert_eq!(d("a.zip", b"PK\x03\x04\0\0"), Archive(Zip));
    assert_eq!(d("a.tar.gz", b"\x1f\x8b\x08\0"), Archive(TarGz));
    assert_eq!(d("a.tgz", b"\x1f\x8b\x08\0"), Archive(TarGz));
    assert_eq!(d("a.ttf", b"\0\x01\0\0\0"), Font);
}

#[test]
fn unknown_text_ext_is_text() {
    assert_eq!(d("notes.log", b"hello\n"), Text);
    assert_eq!(d("Makefile", b"all:\n"), Code("make".into()));
}

#[test]
fn binary_named_txt_is_binary() {
    assert_eq!(d("x.txt", &[0u8, 159, 146, 150, 0, 0]), Binary);
}

#[test]
fn utf16_bom_is_text() {
    assert_eq!(d("x.txt", &[0xFF, 0xFE, b'h', 0, b'i', 0]), Text);
}

#[test]
fn magic_beats_ext() {
    assert_eq!(d("x.txt", b"%PDF-1.7..."), Pdf);
}

#[test]
fn rtf_is_a_rich_document_not_text() {
    // Quick Look draws RTF formatted; plain text would show its markup.
    let k = d("letter.rtf", b"{\\rtf1\\ansi hello}");
    assert_eq!(k, RichText);
    assert!(!double_click_to_viewer(&k));
    assert!(viewer_supports(&k));
}

#[test]
fn routing() {
    assert!(!double_click_to_viewer(&Archive(Zip)));
    assert!(!double_click_to_viewer(&IWork));
    assert!(!double_click_to_viewer(&Binary));
    assert!(double_click_to_viewer(&Mesh(ThreeMf)));
    assert!(viewer_supports(&Archive(Zip)));
    assert!(!viewer_supports(&Binary));
}

#[test]
fn limits() {
    assert_eq!(Limits::PANE.text_bytes, 1 << 20);
    assert_eq!(Limits::PANE.markdown_bytes, 256 << 10);
    assert_eq!(Limits::PANE.csv_rows, 200);
    assert_eq!(Limits::PANE.csv_bytes, 8 << 20);
    assert_eq!(Limits::VIEWER.text_bytes, 50 << 20);
    assert_eq!(Limits::VIEWER.csv_rows, 10_000);
    assert_eq!(Limits::VIEWER.csv_bytes, 64 << 20);
    assert_eq!(Limits::VIEWER.triangles, 5_000_000);
    assert_eq!(Limits::PANE.archive_entries, 100_000);
}
