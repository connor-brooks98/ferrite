//! The paged-view models: Word documents (`office::doc`) and PowerPoint decks (`office::deck`),
//! on the generated fixtures in `tests/data` (see `make_fixtures.py`) and small packages built
//! here.

use preview::office::deck::{self, Anchor, Deck, Geom, ItemKind};
use preview::office::doc::{self, Block, Inline, LineSpacing, Paragraph};
use preview::{Cancel, Error};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::AtomicBool};

fn live() -> Cancel {
    Arc::new(AtomicBool::new(false))
}

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

fn package(parts: &[(&str, &str)]) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let o = zip::write::SimpleFileOptions::default();
    for (name, d) in parts {
        w.start_file(*name, o).unwrap();
        w.write_all(d.as_bytes()).unwrap();
    }
    w.finish().unwrap().into_inner()
}

const W: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#;

fn docx_file(dir: &Path, body: &str, styles: Option<&str>, numbering: Option<&str>) -> PathBuf {
    let doc = format!(r#"<?xml version="1.0"?><w:document {W}><w:body>{body}</w:body></w:document>"#);
    let st = styles.map(|s| format!(r#"<?xml version="1.0"?><w:styles {W}>{s}</w:styles>"#));
    let nu = numbering.map(|s| format!(r#"<?xml version="1.0"?><w:numbering {W}>{s}</w:numbering>"#));
    let rels = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="s" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/><Relationship Id="n" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering" Target="numbering.xml"/></Relationships>"#;
    let mut parts = vec![
        ("[Content_Types].xml", "<Types/>".to_string()),
        ("word/document.xml", doc),
        ("word/_rels/document.xml.rels", rels.to_string()),
    ];
    if let Some(s) = st {
        parts.push(("word/styles.xml", s));
    }
    if let Some(n) = nu {
        parts.push(("word/numbering.xml", n));
    }
    let refs: Vec<(&str, &str)> = parts.iter().map(|(n, d)| (*n, d.as_str())).collect();
    let p = dir.join("t.docx");
    std::fs::write(&p, package(&refs)).unwrap();
    p
}

fn paragraphs(blocks: &[Block]) -> Vec<&Paragraph> {
    let mut out = Vec::new();
    for b in blocks {
        match b {
            Block::Para(p) => out.push(p),
            Block::Table(t) => {
                for c in t.rows.iter().flatten() {
                    out.extend(paragraphs(&c.blocks));
                }
            }
        }
    }
    out
}

fn text(p: &Paragraph) -> String {
    p.spans
        .iter()
        .map(|s| match &s.inline {
            Inline::Text(t) => t.as_str(),
            Inline::Tab => "\t",
            _ => "",
        })
        .collect()
}

#[test]
fn docx_fixture_styles_lists_tables_images() {
    let d = doc::read(&data("sample.docx"), &doc::Options::VIEWER, &live()).unwrap();
    assert!(!d.truncated);
    // A4 with 1" margins.
    assert!((d.page.width - 595.3).abs() < 0.1 && (d.page.height - 841.9).abs() < 0.1, "{:?}", d.page);
    assert_eq!((d.page.left, d.page.top), (72.0, 72.0));
    let paras = paragraphs(&d.blocks);
    let title = paras[0];
    assert_eq!(text(title), "Ferrite Sample Report");
    let ts = &d.styles[title.spans[0].style as usize];
    assert_eq!((&*ts.font, ts.points()), ("Calibri", 28.0));
    let h1 = paras.iter().find(|p| text(p) == "Section 1: Findings").unwrap();
    let hs = &d.styles[h1.spans[0].style as usize];
    assert_eq!((hs.points(), hs.color), (16.0, Some([0x2F, 0x54, 0x96])));
    assert_eq!(h1.style.before, 12.0);
    assert!(h1.style.keep_with_next);
    // docDefaults spacing: 8 pt after, 259/240 lines.
    assert_eq!(paras[1].style.after, 8.0);
    assert!(matches!(paras[1].style.line, LineSpacing::Multiple(m) if (m - 259.0 / 240.0).abs() < 1e-9));
    // Bullets and per-list numbering (numbering restarts in each section's list? No: one list).
    let markers: Vec<&str> = paras
        .iter()
        .filter_map(|p| p.marker.as_ref().map(|m| m.0.as_str()))
        .take(5)
        .collect();
    assert_eq!(markers, ["•", "•", "•", "1.", "2."]);
    let item = paras.iter().find(|p| p.marker.is_some()).unwrap();
    assert_eq!((item.style.left, item.style.first_line), (36.0, -18.0));
    // Section 1 has a 4 × 5 table with borders and a shaded header row.
    let t = d
        .blocks
        .iter()
        .find_map(|b| match b {
            Block::Table(t) => Some(t),
            _ => None,
        })
        .unwrap();
    assert_eq!((t.columns.len(), t.rows.len()), (4, 5));
    assert!(t.borders);
    assert_eq!(t.rows[0][0].shading, Some([0xD9, 0xE2, 0xF3]));
    assert_eq!(text(paragraphs(&t.rows[1][2].blocks)[0]), "Row 1 col 2");
    // Section 2 has the image (4" × 2.25"), its bytes loaded once.
    let img = paras
        .iter()
        .flat_map(|p| &p.spans)
        .find_map(|s| match s.inline {
            Inline::Image { image, width, height } => Some((image, width, height)),
            _ => None,
        })
        .unwrap();
    assert_eq!((img.1, img.2), (288.0, 162.0));
    assert!(d.images[img.0].as_ref().is_some_and(|b| b.starts_with(b"\x89PNG")));
    assert!(paras.iter().any(|p| p.spans.iter().any(|s| s.inline == Inline::PageBreak)));
    // Header text, footer "Page {PAGE}" with the cached "1" dropped.
    assert_eq!(text(&d.header[0]), "Ferrite sample header");
    let f = &d.footer[0].spans;
    assert!(matches!(&f[0].inline, Inline::Text(t) if t == "Page "));
    assert_eq!(f[1].inline, Inline::PageNumber);
    assert_eq!(f.len(), 2, "{f:?}");
}

#[test]
fn docx_pane_reads_only_the_start_but_knows_the_page() {
    let d = doc::read(&data("sample.docx"), &doc::Options { max_blocks: 3, ..doc::Options::PANE }, &live()).unwrap();
    assert!(d.truncated);
    assert_eq!(d.blocks.len(), 3);
    assert!((d.page.width - 595.3).abs() < 0.1);
    assert_eq!(text(&d.header[0]), "Ferrite sample header");
}

#[test]
fn docx_styles_numbering_and_fields() {
    let dir = tempfile::tempdir().unwrap();
    let styles = r#"<w:docDefaults><w:rPrDefault><w:rPr><w:sz w:val="24"/></w:rPr></w:rPrDefault></w:docDefaults>
<w:style w:type="paragraph" w:default="1" w:styleId="Body"><w:rPr><w:rFonts w:ascii="Georgia"/></w:rPr></w:style>
<w:style w:type="paragraph" w:styleId="Big"><w:basedOn w:val="Body"/><w:rPr><w:sz w:val="40"/><w:b/></w:rPr></w:style>
<w:style w:type="character" w:styleId="Em"><w:rPr><w:i/></w:rPr></w:style>"#;
    let numbering = r#"<w:abstractNum w:abstractNumId="5"><w:lvl w:ilvl="0"><w:start w:val="3"/><w:numFmt w:val="upperRoman"/><w:lvlText w:val="%1."/></w:lvl><w:lvl w:ilvl="1"><w:numFmt w:val="lowerLetter"/><w:lvlText w:val="%1.%2)"/></w:lvl></w:abstractNum><w:num w:numId="9"><w:abstractNumId w:val="5"/></w:num>"#;
    let li = |lvl: u8, t: &str| {
        format!(r#"<w:p><w:pPr><w:numPr><w:ilvl w:val="{lvl}"/><w:numId w:val="9"/></w:numPr></w:pPr><w:r><w:t>{t}</w:t></w:r></w:p>"#)
    };
    let body = format!(
        r#"<w:p><w:pPr><w:pStyle w:val="Big"/><w:jc w:val="center"/></w:pPr><w:r><w:t>Big</w:t></w:r><w:r><w:rPr><w:rStyle w:val="Em"/><w:b w:val="0"/></w:rPr><w:t> em</w:t></w:r></w:p>
<w:p><w:r><w:rPr><w:vanish/></w:rPr><w:t>hidden</w:t></w:r><w:r><w:rPr><w:caps/></w:rPr><w:t>shout</w:t></w:r><w:fldSimple w:instr=" PAGE "><w:r><w:t>7</w:t></w:r></w:fldSimple></w:p>
{}{}{}{}"#,
        li(0, "a"),
        li(1, "b"),
        li(1, "c"),
        li(0, "d")
    );
    let p = docx_file(dir.path(), &body, Some(styles), Some(numbering));
    let d = doc::read(&p, &doc::Options::VIEWER, &live()).unwrap();
    let paras = paragraphs(&d.blocks);
    let big = paras[0];
    assert_eq!(big.style.align, doc::Align::Center);
    let s0 = &d.styles[big.spans[0].style as usize];
    assert_eq!((&*s0.font, s0.points(), s0.bold), ("Georgia", 20.0, true));
    let s1 = &d.styles[big.spans[1].style as usize];
    assert!(s1.italic && !s1.bold);
    assert_eq!(text(paras[1]), "SHOUT");
    assert_eq!(paras[1].spans.last().unwrap().inline, Inline::PageNumber);
    let m: Vec<&str> = paras[2..].iter().map(|p| p.marker.as_ref().unwrap().0.as_str()).collect();
    assert_eq!(m, ["III.", "III.a)", "III.b)", "IV."]);
}

#[test]
fn docx_not_word_is_unsupported() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("x.docx");
    std::fs::write(&p, package(&[("a.txt", "hi")])).unwrap();
    assert!(matches!(doc::read(&p, &doc::Options::VIEWER, &live()), Err(Error::Unsupported)));
    std::fs::write(&p, b"not a zip").unwrap();
    assert!(matches!(doc::read(&p, &doc::Options::VIEWER, &live()), Err(Error::Unsupported)));
}

#[test]
fn docx_cancelled() {
    let c = live();
    c.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(matches!(doc::read(&data("sample.docx"), &doc::Options::VIEWER, &c), Err(Error::Cancelled)));
}

fn all_text(s: &deck::Slide) -> Vec<String> {
    s.items
        .iter()
        .filter_map(|i| match &i.kind {
            ItemKind::Shape(sh) => sh.text.as_ref(),
            _ => None,
        })
        .flat_map(|t| t.paras.iter().map(|p| p.runs.iter().map(|r| r.text.as_str()).collect::<String>()))
        .collect()
}

#[test]
fn pptx_fixture_slides() {
    let mut d = Deck::open(&data("sample.pptx"), &deck::Options::VIEWER, &live()).unwrap();
    assert_eq!(d.slide_count(), 5);
    assert_eq!((d.width.round(), d.height), (960.0, 540.0));
    // 1: title and subtitle placeholders, positioned and styled by the layout and master.
    let s = d.slide(0).unwrap();
    let texts = all_text(&s);
    assert_eq!(texts, ["Ferrite Sample Deck", "Generated test presentation"]);
    let title = s
        .items
        .iter()
        .find_map(|i| match &i.kind {
            ItemKind::Shape(sh) if sh.text.is_some() => Some(sh),
            _ => None,
        })
        .unwrap();
    assert!(title.rect.w > 100.0 && title.rect.h > 20.0, "{:?}", title.rect);
    let run = &title.text.as_ref().unwrap().paras[0].runs[0];
    assert_eq!((run.size, &*run.font), (44.0, "Calibri"));
    assert_eq!(title.text.as_ref().unwrap().paras[0].align, doc::Align::Center);
    assert_eq!(title.text.as_ref().unwrap().anchor, Anchor::Middle);
    // 2: bullets from the master's body style, two levels.
    let s = d.slide(1).unwrap();
    let body = s
        .items
        .iter()
        .filter_map(|i| match &i.kind {
            ItemKind::Shape(sh) => sh.text.as_ref(),
            _ => None,
        })
        .find(|t| t.paras.len() == 5)
        .unwrap();
    assert_eq!(body.paras[0].bullet.as_ref().unwrap().text, "•");
    assert!(body.paras[2].margin_left > body.paras[1].margin_left);
    assert!(body.paras[2].runs[0].size < body.paras[1].runs[0].size);
    // 3: a picture (bytes delivered with this slide) and three filled shapes.
    let s = d.slide(2).unwrap();
    let pic = s.items.iter().find_map(|i| match &i.kind {
        ItemKind::Picture(p) => Some(p),
        _ => None,
    });
    let pic = pic.unwrap();
    assert!(s.images.iter().any(|(i, b)| *i == pic.image && b.starts_with(b"\x89PNG")));
    let geoms: Vec<&Geom> = s
        .items
        .iter()
        .filter_map(|i| match &i.kind {
            ItemKind::Shape(sh) if sh.fill.is_some() => Some(&sh.geom),
            _ => None,
        })
        .collect();
    assert!(geoms.contains(&&Geom::Rect) && geoms.contains(&&Geom::Ellipse), "{geoms:?}");
    assert!(geoms.iter().any(|g| matches!(g, Geom::RoundRect(_))));
    let solid = s
        .items
        .iter()
        .find_map(|i| match &i.kind {
            ItemKind::Shape(sh) if sh.geom == Geom::Rect && sh.fill.is_some() => sh.fill,
            _ => None,
        })
        .unwrap();
    assert!((solid[0] - 0x2F as f64 / 255.0).abs() < 1e-6);
    // 4: styled runs and a 4 × 3 table as 12 cells with a header row.
    let s = d.slide(3).unwrap();
    let runs: Vec<&deck::TextRun> = s
        .items
        .iter()
        .filter_map(|i| match &i.kind {
            ItemKind::Shape(sh) => sh.text.as_ref(),
            _ => None,
        })
        .flat_map(|t| t.paras.iter().flat_map(|p| &p.runs))
        .collect();
    let red = runs.iter().find(|r| r.text == "Big bold red ").unwrap();
    assert!(red.bold && red.size == 40.0 && (red.color[0] - 0xC0 as f64 / 255.0).abs() < 1e-6);
    assert!(runs.iter().any(|r| r.text == "and italic grey" && r.italic));
    let cells = all_text(&s).iter().filter(|t| t.starts_with('R') && t.len() == 4).count();
    assert_eq!(cells, 12);
    assert!(runs.iter().any(|r| r.text == "R0C1" && r.bold));
    // 5: two content placeholders.
    let s = d.slide(4).unwrap();
    let t = all_text(&s);
    assert!(t.contains(&"Left column text".to_string()) && t.contains(&"Right column text".to_string()));
    assert!(matches!(d.slide(5), Err(Error::Unsupported)));
}

#[test]
fn pptx_not_a_deck_is_unsupported() {
    assert!(matches!(
        Deck::open(&data("sample.docx"), &deck::Options::VIEWER, &live()),
        Err(Error::Unsupported)
    ));
}
