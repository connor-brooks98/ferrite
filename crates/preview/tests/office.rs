use preview::office::{Budget, office_reading_markdown, office_reading_markdown_with};
use preview::{Cancel, Error};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::AtomicBool};

fn package(parts: &[(&str, &str)]) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let o = zip::write::SimpleFileOptions::default();
    for (name, data) in parts {
        w.start_file(*name, o).unwrap();
        w.write_all(data.as_bytes()).unwrap();
    }
    w.finish().unwrap().into_inner()
}

fn write(dir: &Path, name: &str, data: &[u8]) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, data).unwrap();
    p
}

fn live() -> Cancel {
    Arc::new(AtomicBool::new(false))
}

const W: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;

fn docx_bytes(body: &str) -> Vec<u8> {
    let doc = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><w:document {W}><w:body>{body}</w:body></w:document>"#
    );
    package(&[
        ("[Content_Types].xml", "<Types/>"),
        ("word/document.xml", &doc),
    ])
}

const BODY: &str = r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Title</w:t></w:r></w:p><w:p><w:r><w:t>Body</w:t></w:r></w:p>"#;

#[test]
fn docx_to_markdown() {
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "a.docx", &docx_bytes(BODY));
    let md = office_reading_markdown(&p, 1 << 20, &live()).unwrap();
    assert!(md.contains("# Title") && md.contains("Body"), "{md}");
}

#[test]
fn docx_styles_lists_and_entities() {
    let body = r#"<w:p><w:pPr><w:pStyle w:val="Title"/></w:pPr><w:r><w:t>Doc</w:t></w:r></w:p>
<w:p><w:r><w:rPr><w:b/></w:rPr><w:t>bold</w:t></w:r><w:r><w:t xml:space="preserve"> and </w:t></w:r><w:r><w:rPr><w:i/></w:rPr><w:t>ital</w:t></w:r><w:r><w:t>&amp; more</w:t></w:r></w:p>
<w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>one</w:t></w:r></w:p>
<w:p><w:pPr><w:numPr><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>two</w:t><w:tab/><w:t>x</w:t></w:r></w:p>
<w:p><w:pPr><w:pStyle w:val="Heading3"/></w:pPr><w:r><w:t>Deep</w:t></w:r></w:p>"#;
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "a.docx", &docx_bytes(body));
    let md = office_reading_markdown(&p, 1 << 20, &live()).unwrap();
    assert!(md.starts_with("# Doc\n"), "{md}");
    assert!(md.contains("**bold** and _ital_\\& more"), "{md}");
    assert!(md.contains("- one\n- two x\n"), "{md}");
    assert!(md.contains("### Deep"), "{md}");
}

#[test]
fn docx_table() {
    let body = r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Name</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Qty</w:t></w:r></w:p></w:tc></w:tr>
<w:tr><w:tc><w:p><w:r><w:t>a|b</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>3</w:t></w:r></w:p></w:tc></w:tr></w:tbl><w:p><w:r><w:t>after</w:t></w:r></w:p>"#;
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "a.docx", &docx_bytes(body));
    let md = office_reading_markdown(&p, 1 << 20, &live()).unwrap();
    assert!(
        md.contains("| Name | Qty |\n| --- | --- |\n| a\\|b | 3 |\n"),
        "{md}"
    );
    assert!(md.contains("after"), "{md}");
}

const P: &str = r#"xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#;

fn slide(title: &str, body: &str) -> String {
    format!(
        r#"<p:sld {P}><p:cSld><p:spTree>
<p:sp><p:nvSpPr><p:cNvPr id="3" name="Body"/><p:cNvSpPr/><p:nvPr><p:ph idx="1"/></p:nvPr></p:nvSpPr><p:txBody><a:p><a:r><a:t>{body}</a:t></a:r></a:p></p:txBody></p:sp>
<p:sp><p:nvSpPr><p:cNvPr id="2" name="T"/><p:cNvSpPr/><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:txBody><a:p><a:r><a:t>{title}</a:t></a:r></a:p></p:txBody></p:sp>
</p:spTree></p:cSld></p:sld>"#
    )
}

#[test]
fn pptx_slides_in_presentation_order() {
    // File names are in the opposite order to the sldIdLst.
    let pres = format!(
        r#"<p:presentation {P}><p:sldIdLst><p:sldId id="256" r:id="rId2"/><p:sldId id="257" r:id="rId1"/></p:sldIdLst></p:presentation>"#
    );
    let rels = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="x" Target="slides/slide1.xml"/><Relationship Id="rId2" Type="x" Target="slides/slide2.xml"/></Relationships>"#;
    let bytes = package(&[
        ("ppt/presentation.xml", &pres),
        ("ppt/_rels/presentation.xml.rels", rels),
        ("ppt/slides/slide1.xml", &slide("First file", "f1 body")),
        ("ppt/slides/slide2.xml", &slide("Second file", "f2 body")),
    ]);
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "a.pptx", &bytes);
    let md = office_reading_markdown(&p, 1 << 20, &live()).unwrap();
    let a = md.find("## Slide 1").unwrap();
    let b = md.find("## Slide 2").unwrap();
    assert!(a < b, "{md}");
    let (s2, s1) = (
        md.find("Second file").unwrap(),
        md.find("First file").unwrap(),
    );
    assert!(a < s2 && s2 < b && b < s1, "{md}");
    // Title placeholder comes before the body even though it is later in the XML.
    assert!(
        md.find("Second file").unwrap() < md.find("f2 body").unwrap(),
        "{md}"
    );
}

#[test]
fn pptx_without_rels_sorts_numerically() {
    let bytes = package(&[
        ("ppt/presentation.xml", "<presentation/>"),
        ("ppt/slides/slide10.xml", &slide("Ten", "x")),
        ("ppt/slides/slide2.xml", &slide("Two", "x")),
    ]);
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "a.pptx", &bytes);
    let md = office_reading_markdown(&p, 1 << 20, &live()).unwrap();
    assert!(md.find("Two").unwrap() < md.find("Ten").unwrap(), "{md}");
}

#[test]
fn xlsx_shared_strings_and_numbers() {
    let wb = r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
    let rels = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="x" Target="worksheets/sheet1.xml"/></Relationships>"#;
    let sst = r#"<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><si><t>Item</t></si><si><r><t>Va</t></r><r><t>lue</t></r></si><si><t>Pipe|Cell</t></si></sst>"#;
    let sheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>
<row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c></row>
<row r="2"><c r="A2" t="s"><v>2</v></c><c r="B2"><v>42.5</v></c></row>
<row r="3"><c r="A3" t="inlineStr"><is><t>inline</t></is></c><c r="C3" t="b"><v>1</v></c></row>
</sheetData></worksheet>"#;
    let bytes = package(&[
        ("xl/workbook.xml", wb),
        ("xl/_rels/workbook.xml.rels", rels),
        ("xl/sharedStrings.xml", sst),
        ("xl/worksheets/sheet1.xml", sheet),
    ]);
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "a.xlsx", &bytes);
    let md = office_reading_markdown(&p, 1 << 20, &live()).unwrap();
    assert!(md.starts_with("## Data\n"), "{md}");
    assert!(
        md.contains("| Item | Value |  |\n| --- | --- | --- |\n"),
        "{md}"
    );
    assert!(md.contains("| Pipe\\|Cell | 42.5 |  |\n"), "{md}");
    assert!(md.contains("| inline |  | TRUE |"), "{md}");
}

#[test]
fn xlsx_row_cap_notes_truncation() {
    let mut rows = String::new();
    for r in 1..=1_005 {
        rows.push_str(&format!(r#"<row r="{r}"><c r="A{r}"><v>{r}</v></c></row>"#));
    }
    let sheet = format!(
        r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>{rows}</sheetData></worksheet>"#
    );
    let bytes = package(&[
        ("xl/workbook.xml", "<workbook/>"),
        ("xl/worksheets/sheet1.xml", &sheet),
    ]);
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "a.xlsx", &bytes);
    let md = office_reading_markdown(&p, 1 << 20, &live()).unwrap();
    assert!(
        md.contains("| 1000 |") && !md.contains("| 1001 |"),
        "tail: {}",
        &md[md.len() - 80..]
    );
    assert!(md.contains("first 1000 rows"), "{}", &md[md.len() - 80..]);
}

#[test]
fn not_office_is_error() {
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "a.docx", b"just text");
    assert!(office_reading_markdown(&p, 1 << 20, &live()).is_err());
}

#[test]
fn legacy_doc_is_unsupported() {
    let mut b = vec![0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
    b.extend_from_slice(&[0u8; 600]);
    let d = tempfile::tempdir().unwrap();
    for name in ["a.doc", "a.ppt", "a.xls"] {
        let p = write(d.path(), name, &b);
        assert!(matches!(
            office_reading_markdown(&p, 1 << 20, &live()),
            Err(Error::Unsupported)
        ));
    }
}

#[test]
fn zip_that_is_not_office_is_unsupported() {
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "a.docx", &package(&[("readme.txt", "hi")]));
    assert!(matches!(
        office_reading_markdown(&p, 1 << 20, &live()),
        Err(Error::Unsupported)
    ));
}

#[test]
fn output_truncated_on_char_boundary() {
    let body = format!(r#"<w:p><w:r><w:t>{}</w:t></w:r></w:p>"#, "é".repeat(100));
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "a.docx", &docx_bytes(&body));
    let md = office_reading_markdown(&p, 21, &live()).unwrap();
    assert_eq!(md.len(), 20, "{md}");
    assert!(md.chars().all(|c| c == 'é'));
}

#[test]
fn truncated_zip_never_panics() {
    let bytes = docx_bytes(BODY);
    let d = tempfile::tempdir().unwrap();
    let mut cut = 0;
    while cut < bytes.len() {
        let p = write(d.path(), "t.docx", &bytes[..cut]);
        let _ = office_reading_markdown(&p, 1 << 20, &live());
        cut += 7;
    }
}

#[test]
fn malformed_xml_is_error() {
    let bytes = package(&[("word/document.xml", "<w:document><w:body><w:p></w:body>")]);
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "a.docx", &bytes);
    assert!(matches!(
        office_reading_markdown(&p, 1 << 20, &live()),
        Err(Error::Malformed(_))
    ));
}

#[test]
fn xlsx_sheet_name_attribute_is_unescaped() {
    let wb = r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="P&amp;L &lt;2026&gt;" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
    let rels = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="x" Target="worksheets/sheet1.xml"/></Relationships>"#;
    let sheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>x</t></is></c></row></sheetData></worksheet>"#;
    let bytes = package(&[
        ("xl/workbook.xml", wb),
        ("xl/_rels/workbook.xml.rels", rels),
        ("xl/worksheets/sheet1.xml", sheet),
    ]);
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "a.xlsx", &bytes);
    let md = office_reading_markdown(&p, 1 << 20, &live()).unwrap();
    assert!(!md.contains("&amp;") && !md.contains("&lt;"), "{md}");
    let blocks = preview::markdown::markdown(&md, d.path());
    let preview::markdown::Block::Heading { content, .. } = &blocks[0] else {
        panic!("{blocks:?}");
    };
    let text: String = content
        .iter()
        .map(|i| match i {
            preview::markdown::Inline::Text { s, .. } => s.as_str(),
            _ => "",
        })
        .collect();
    assert_eq!(text, "P&L <2026>");
}

fn pptx_bytes(slides: &[String]) -> Vec<u8> {
    let names: Vec<String> = (1..=slides.len())
        .map(|i| format!("ppt/slides/slide{i}.xml"))
        .collect();
    let mut parts: Vec<(&str, &str)> =
        vec![("ppt/presentation.xml", "<p:presentation xmlns:p=\"x\"/>")];
    for (n, s) in names.iter().zip(slides) {
        parts.push((n, s));
    }
    package(&parts)
}

#[test]
fn cancelled_reading_view_stops() {
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "a.docx", &docx_bytes(BODY));
    let c = live();
    c.store(true, std::sync::atomic::Ordering::Relaxed);
    let r = office_reading_markdown(&p, 1 << 20, &c);
    assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
}

#[test]
fn total_inflated_bytes_have_a_budget() {
    // Five slides of ~1 MB each against a 3 MB total: the first ones are shown, then a note.
    let pad = " ".repeat(1 << 20);
    let slides: Vec<String> = (1..=5)
        .map(|i| slide(&format!("T{i}"), &format!("B{i}{pad}")))
        .collect();
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "a.pptx", &pptx_bytes(&slides));
    let budget = Budget {
        inflated: 3 << 20,
        ..Budget::DEFAULT
    };
    let md = office_reading_markdown_with(&p, 50 << 20, &live(), budget).unwrap();
    assert!(md.contains("T1") && md.contains("T2"), "{}", md.len());
    assert!(!md.contains("T5"));
    assert!(
        md.contains("too large to show in full"),
        "{}",
        &md[md.len() - 80..]
    );
}

#[test]
fn xml_elements_have_a_budget() {
    let body = "<w:p/>".repeat(20_000);
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "a.docx", &docx_bytes(&body));
    let budget = Budget {
        elements: 10_000,
        ..Budget::DEFAULT
    };
    let r = office_reading_markdown_with(&p, 1 << 20, &live(), budget);
    assert!(matches!(r, Err(Error::TooLarge)), "{r:?}");
}

/// Every block's inline text, and whether any inline carries a link.
fn rendered_text(md: &str) -> (String, bool) {
    use preview::markdown::{Block, Inline};
    let blocks = preview::markdown::markdown(md, Path::new("/tmp"));
    let mut text = String::new();
    let mut linked = false;
    let mut stack: Vec<&Block> = blocks.iter().rev().collect();
    while let Some(b) = stack.pop() {
        let inl: &[Inline] = match b {
            Block::Paragraph(v) | Block::Heading { content: v, .. } => v,
            Block::Table { header, rows, .. } => {
                for c in header.iter().chain(rows.iter().flatten()) {
                    for i in c {
                        if let Inline::Text { s, link, .. } = i {
                            text.push_str(s);
                            text.push(' ');
                            linked |= link.is_some();
                        }
                    }
                }
                continue;
            }
            Block::List { .. } | Block::Quote(_) | Block::Code { .. } => {
                text.push_str("<<block>>");
                continue;
            }
            _ => continue,
        };
        for i in inl {
            match i {
                Inline::Text { s, link, .. } => {
                    text.push_str(s);
                    linked |= link.is_some();
                }
                Inline::Image { .. } => linked = true,
                _ => {}
            }
        }
        text.push('\n');
    }
    (text, linked)
}

/// XML text (escaped as it appears in the part) and what it decodes to.
const HOSTILE: &str =
    "1. [run](file:///x.command) &lt;http://e.com&gt; ![i](a.png) `c` *e* _u_ # h | p &amp;lt;";
const HOSTILE_TEXT: &str =
    "1. [run](file:///x.command) <http://e.com> ![i](a.png) `c` *e* _u_ # h | p &lt;";

#[test]
fn docx_text_cannot_inject_markdown() {
    let body = format!(
        r#"<w:p><w:r><w:t>{HOSTILE}</w:t></w:r></w:p><w:p><w:pPr><w:pStyle w:val="Heading2"/></w:pPr><w:r><w:t>{HOSTILE}</w:t></w:r></w:p><w:p><w:r><w:t>- not a list</w:t></w:r></w:p><w:p><w:r><w:t>&gt; not a quote</w:t></w:r></w:p>"#
    );
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "a.docx", &docx_bytes(&body));
    let md = office_reading_markdown(&p, 1 << 20, &live()).unwrap();
    let (text, linked) = rendered_text(&md);
    assert!(!linked, "{md}");
    assert_eq!(
        text,
        format!("{HOSTILE_TEXT}\n{HOSTILE_TEXT}\n- not a list\n> not a quote\n"),
        "{md}"
    );
}

#[test]
fn xlsx_and_pptx_text_cannot_inject_markdown() {
    let wb = r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="[s](smb://h)" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
    let rels = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="x" Target="worksheets/sheet1.xml"/></Relationships>"#;
    let sheet = format!(
        r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>{HOSTILE}</t></is></c></row></sheetData></worksheet>"#
    );
    let bytes = package(&[
        ("xl/workbook.xml", wb),
        ("xl/_rels/workbook.xml.rels", rels),
        ("xl/worksheets/sheet1.xml", &sheet),
    ]);
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "a.xlsx", &bytes);
    let md = office_reading_markdown(&p, 1 << 20, &live()).unwrap();
    let (text, linked) = rendered_text(&md);
    assert!(!linked, "{md}");
    assert!(text.starts_with("[s](smb://h)\n"), "{text}");
    assert!(text.contains(HOSTILE_TEXT), "{text}");

    let p = write(
        d.path(),
        "a.pptx",
        &pptx_bytes(&[slide("[t](file:///x)", HOSTILE)]),
    );
    let md = office_reading_markdown(&p, 1 << 20, &live()).unwrap();
    let (text, linked) = rendered_text(&md);
    assert!(!linked, "{md}");
    assert!(text.contains("[t](file:///x)\n"), "{text}");
    assert!(text.contains(HOSTILE_TEXT), "{text}");
}
