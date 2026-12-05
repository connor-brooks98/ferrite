//! Reading-view text for Office Open XML files (.docx, .pptx, .xlsx) as Markdown.
//!
//! A small reader on the zip + quick-xml already used elsewhere; legacy binary formats
//! (.doc/.ppt/.xls) and anything that is not a zip are `Unsupported`.
//!
//! [`doc`] and [`deck`] read the same packages into models for the paged views (Word pages,
//! PowerPoint slides); they share this module's budgets, cancel checks and part reader.

pub mod deck;
pub mod doc;
mod dom;

use crate::{Cancel, Error};
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;
use std::sync::atomic::Ordering;

/// Files above this are refused outright.
const MAX_FILE: u64 = 200 << 20;
/// Uncompressed cap for each XML part (zip-bomb guard).
const PART_CAP: u64 = 64 << 20;
const MAX_ROWS: usize = 1_000;
const MAX_COLS: usize = 256;

/// How many XML events to walk between cancellation checks.
const CANCEL_EVERY: usize = 4096;

type Zip = zip::ZipArchive<BufReader<File>>;

/// Totals across all parts of one document, so a file of thousands of parts can't keep a
/// thread inflating long after its window closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// Uncompressed bytes read, all parts together.
    pub inflated: u64,
    /// XML elements walked, all parts together.
    pub elements: u64,
}

impl Budget {
    pub const DEFAULT: Budget = Budget {
        inflated: 256 << 20,
        elements: 8_000_000,
    };
    /// The viewer's paged views read every part of a long document, images included.
    pub const PAGES: Budget = Budget {
        inflated: 1 << 30,
        elements: 16_000_000,
    };
}

/// Running state of one conversion: what is left of the budget, and the cancel flag.
struct Rd {
    left: Budget,
    cancel: Cancel,
    events: usize,
    /// Largest part read (`PART_CAP`, or less for the pane).
    part_cap: u64,
    /// Something was left out on the way (relationships past the cap, over-long ones).
    truncated: bool,
}

impl Rd {
    fn new(budget: Budget, cancel: &Cancel) -> Rd {
        Rd {
            left: budget,
            cancel: cancel.clone(),
            events: 0,
            part_cap: PART_CAP,
            truncated: false,
        }
    }

    fn check(&self) -> Result<(), Error> {
        if self.cancel.load(Ordering::Relaxed) {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// Reader that fails as soon as `cancel` is set.
struct CancelRead<'a, R> {
    inner: R,
    cancel: &'a Cancel,
}

impl<R: Read> Read for CancelRead<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(std::io::Error::other("cancelled"));
        }
        self.inner.read(buf)
    }
}

fn malformed(e: impl std::fmt::Display) -> Error {
    Error::Malformed(e.to_string())
}

/// Convert an Office Open XML file to Markdown, at most `limit` bytes. Checks `cancel` per
/// part and while walking XML; stops after `Budget::DEFAULT`.
pub fn office_reading_markdown(
    path: &Path,
    limit: usize,
    cancel: &Cancel,
) -> Result<String, Error> {
    office_reading_markdown_with(path, limit, cancel, Budget::DEFAULT)
}

/// `office_reading_markdown` with an explicit budget (tests use small ones).
#[doc(hidden)]
pub fn office_reading_markdown_with(
    path: &Path,
    limit: usize,
    cancel: &Cancel,
    budget: Budget,
) -> Result<String, Error> {
    let mut rd = Rd::new(budget, cancel);
    let mut zip = open_package(path, &rd)?;
    let mut out = if zip.by_name("word/document.xml").is_ok() {
        docx(&mut zip, &mut rd, limit)?
    } else if zip.by_name("ppt/presentation.xml").is_ok() {
        pptx(&mut zip, &mut rd, limit)?
    } else if zip.by_name("xl/workbook.xml").is_ok() {
        xlsx(&mut zip, &mut rd, limit)?
    } else {
        return Err(Error::Unsupported);
    };
    if out.len() > limit {
        let mut cut = limit;
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
    }
    Ok(out)
}

// ---- zip / xml helpers ----

/// The zip of an Office Open XML file: at most `MAX_FILE` bytes, and a zip at all (legacy
/// binary formats and anything else are `Unsupported`).
fn open_package(path: &Path, rd: &Rd) -> Result<Zip, Error> {
    rd.check()?;
    let mut file = File::open(path)?;
    if file.metadata()?.len() > MAX_FILE {
        return Err(Error::TooLarge);
    }
    let mut magic = [0u8; 4];
    if file.read_exact(&mut magic).is_err() || magic[..2] != *b"PK" {
        return Err(Error::Unsupported);
    }
    Zip::new(BufReader::new(file)).map_err(malformed)
}

/// A whole part, capped at `PART_CAP` and at what is left of the inflated-bytes budget.
fn read_part(zip: &mut Zip, rd: &mut Rd, name: &str) -> Result<Vec<u8>, Error> {
    read_part_capped(zip, rd, name, PART_CAP)
}

/// `read_part` with a smaller cap than `PART_CAP` (embedded images).
fn read_part_capped(zip: &mut Zip, rd: &mut Rd, name: &str, cap: u64) -> Result<Vec<u8>, Error> {
    rd.check()?;
    let f = zip
        .by_name(name)
        .map_err(|_| Error::Malformed(format!("missing part {name}")))?;
    let cap = cap.min(rd.part_cap).min(rd.left.inflated);
    if f.size() > cap {
        return Err(Error::TooLarge);
    }
    let mut out = Vec::new();
    let r = CancelRead {
        inner: f,
        cancel: &rd.cancel,
    }
    .take(cap + 1)
    .read_to_end(&mut out);
    rd.check()?;
    r.map_err(malformed)?;
    if out.len() as u64 > cap {
        return Err(Error::TooLarge);
    }
    rd.left.inflated -= out.len() as u64;
    Ok(out)
}

fn read_part_opt(zip: &mut Zip, rd: &mut Rd, name: &str) -> Result<Option<Vec<u8>>, Error> {
    if zip.by_name(name).is_err() {
        return Ok(None);
    }
    read_part(zip, rd, name).map(Some)
}

/// Note appended when the budget stops a multi-part document part-way.
const CUT_NOTE: &str = "_The rest of this document is too large to show in full._\n\n";

/// An attribute's value with XML references (`&amp;`, `&#38;`) resolved; the raw text when it
/// holds an unknown entity.
fn attr(e: &BytesStart, local: &str) -> Option<String> {
    e.attributes()
        .flatten()
        .find_map(|a| (a.key.local_name().as_ref() == local).then(|| attr_value(&a)))
}

/// An attribute's value with references resolved (the raw text when one is unknown).
fn attr_value(a: &quick_xml::events::attributes::Attribute) -> String {
    a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
        .map(|v| v.into_owned())
        .unwrap_or_else(|_| a.value.to_string())
}

/// The relationship id attribute (`r:id`), not a plain `id`.
fn rel_id(e: &BytesStart) -> Option<String> {
    e.attributes().flatten().find_map(|a| {
        let k = a.key;
        (k.local_name().as_ref() == "id" && k.prefix().is_some()).then(|| a.value.to_string())
    })
}

enum Ev<'a> {
    Start(&'a BytesStart<'a>),
    End(&'a str),
    Text(&'a str),
}

/// Walk the events of an XML part (empty elements arrive as Start + End). The callback returns
/// false to stop early. Elements count against the budget; `cancel` is checked periodically.
fn walk(xml: &[u8], rd: &mut Rd, mut f: impl FnMut(Ev) -> bool) -> Result<(), Error> {
    let mut r = Reader::from_reader(xml);
    r.config_mut().expand_empty_elements = true;
    let mut buf = Vec::new();
    loop {
        rd.events += 1;
        if rd.events.is_multiple_of(CANCEL_EVERY) {
            rd.check()?;
        }
        let go = match r.read_event_into(&mut buf).map_err(malformed)? {
            Event::Start(e) => {
                if rd.left.elements == 0 {
                    return Err(Error::TooLarge);
                }
                rd.left.elements -= 1;
                f(Ev::Start(&e))
            }
            Event::End(e) => f(Ev::End(e.local_name().as_ref())),
            Event::Text(t) => f(Ev::Text(&t.xml10_content())),
            Event::CData(t) => f(Ev::Text(&t.into_inner())),
            Event::GeneralRef(g) => {
                let s = match g.resolve_char_ref().map_err(malformed)? {
                    Some(c) => c.to_string(),
                    None => match g.xml10_content().as_ref() {
                        "lt" => "<".into(),
                        "gt" => ">".into(),
                        "amp" => "&".into(),
                        "apos" => "'".into(),
                        "quot" => "\"".into(),
                        _ => String::new(),
                    },
                };
                f(Ev::Text(&s))
            }
            Event::Eof => return Ok(()),
            _ => true,
        };
        if !go {
            return Ok(());
        }
        buf.clear();
    }
}

/// The package part a relationship id points at.
fn rel_target(rels: &[Rel], id: &str) -> Option<String> {
    rel_by_id(rels, id).map(|r| r.target.clone())
}

/// One relationship of a part: its id, type (the URI's last segment, e.g. "slideLayout"),
/// target and whether the target is outside the package.
#[derive(Debug, Clone)]
struct Rel {
    id: String,
    kind: String,
    target: String,
    external: bool,
}

/// Relationships kept per part at most (real parts have a few thousand).
const MAX_RELS: usize = 65_536;

/// The relationships of part `name` (from `dir/_rels/file.rels`), targets resolved to part
/// names, sorted by id for `rel_by_id`; empty when the part has none.
fn part_rels(zip: &mut Zip, rd: &mut Rd, name: &str) -> Result<Vec<Rel>, Error> {
    let (dir, file) = name.rsplit_once('/').unwrap_or(("", name));
    let rels_name = if dir.is_empty() {
        String::from("_rels/") + file + ".rels"
    } else {
        String::from(dir) + "/_rels/" + file + ".rels"
    };
    let Some(xml) = read_part_opt(zip, rd, &rels_name)? else {
        return Ok(Vec::new());
    };
    let mut v = Vec::new();
    let mut dropped = false;
    walk(&xml, rd, |ev| {
        if let Ev::Start(e) = ev
            && e.local_name().as_ref() == "Relationship"
            && let (Some(id), Some(t)) = (attr(e, "Id"), attr(e, "Target"))
        {
            if id.len() > MAX_ID || t.len() > MAX_TARGET {
                dropped = true;
                return true;
            }
            let external = attr(e, "TargetMode").is_some_and(|m| m == "External");
            let kind = attr(e, "Type")
                .and_then(|t| t.rsplit('/').next().map(str::to_string))
                .unwrap_or_default();
            let target = if external { t } else { resolve(dir, &t) };
            v.push(Rel {
                id,
                kind,
                target,
                external,
            });
        }
        if v.len() >= MAX_RELS {
            dropped = true;
            return false;
        }
        true
    })?;
    rd.truncated |= dropped;
    // Stable: of duplicate ids the first stays first.
    v.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(v)
}

/// The in-package relationship with this id (binary search; `rels` from `part_rels`).
fn rel_by_id<'r>(rels: &'r [Rel], id: &str) -> Option<&'r Rel> {
    let i = rels.partition_point(|r| r.id.as_str() < id);
    rels.get(i).filter(|r| r.id == id && !r.external)
}

/// Longest font face kept from a file (longer ones are ignored: real names are short, and a
/// face is shared by many styles and runs).
const MAX_FACE: usize = 128;
/// Longest id or style name kept from a file.
const MAX_ID: usize = 256;
/// Longest relationship target kept.
const MAX_TARGET: usize = 1024;

/// A font face from an attribute, if it is of a sane length.
fn face(s: &str) -> Option<&str> {
    (s.len() <= MAX_FACE).then_some(s)
}

/// An id or name from an attribute, if it is of a sane length.
fn short_id(s: &str) -> Option<&str> {
    (s.len() <= MAX_ID).then_some(s)
}

/// A theme's (major, minor) Latin typefaces: headings and body text.
fn theme_fonts(theme: dom::El) -> (String, String) {
    let scheme = theme.path("themeElements/fontScheme");
    let face = |which: &str| {
        scheme
            .and_then(|s| s.kid(which))
            .and_then(|s| s.kid("latin"))
            .and_then(|l| l.attr("typeface"))
            .and_then(face)
            .unwrap_or("")
            .to_string()
    };
    (face("majorFont"), face("minorFont"))
}

/// Resolve a relationship target against the directory of the part that owns it.
fn resolve(dir: &str, target: &str) -> String {
    let joined;
    let full = if let Some(t) = target.strip_prefix('/') {
        t
    } else {
        joined = format!("{dir}/{target}");
        &joined
    };
    let mut parts: Vec<&str> = Vec::new();
    for seg in full.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

/// Numbered parts like `ppt/slides/slide12.xml`, sorted numerically.
fn numbered_parts(zip: &Zip, prefix: &str) -> Vec<String> {
    let mut v: Vec<(u64, String)> = zip
        .file_names()
        .filter_map(|n| {
            let n = n.ok()?;
            let num = n.strip_prefix(prefix)?.strip_suffix(".xml")?;
            Some((num.parse().ok()?, n.to_string()))
        })
        .collect();
    v.sort();
    v.into_iter().map(|(_, n)| n).collect()
}

/// Document text made inert for the Markdown renderer: every character that could start
/// Markdown syntax (links, images, autolinks, HTML, code, emphasis, headings, quotes, list and
/// table markers, entity references) is backslash-escaped, and so is the `.` of a leading
/// ordered-list marker (`1. `). CommonMark drops the backslashes when rendering.
fn md_escape(t: &str) -> String {
    let mut out = String::with_capacity(t.len() + t.len() / 8);
    let mut lead = true;
    let mut chars = t.chars().peekable();
    while let Some(c) = chars.next() {
        let special = matches!(
            c,
            '\\' | '`'
                | '*'
                | '_'
                | '['
                | ']'
                | '('
                | ')'
                | '#'
                | '+'
                | '-'
                | '!'
                | '<'
                | '>'
                | '|'
                | '~'
                | '&'
                | '='
        ) || (lead && c == '.' && chars.peek().is_none_or(|n| n.is_whitespace()));
        if special {
            out.push('\\');
        }
        out.push(c);
        lead = lead && (c.is_ascii_digit() || c == ' ' || c == '\t');
    }
    out
}

/// A table cell on one line (its text is already escaped).
fn cell_text(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Append a Markdown table (first row is the header).
fn push_table(out: &mut String, rows: &[Vec<String>]) {
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    if cols == 0 {
        return;
    }
    for (i, row) in rows.iter().enumerate() {
        out.push('|');
        for c in 0..cols {
            out.push(' ');
            out.push_str(&cell_text(row.get(c).map_or("", String::as_str)));
            out.push_str(" |");
        }
        out.push('\n');
        if i == 0 {
            out.push('|');
            for _ in 0..cols {
                out.push_str(" --- |");
            }
            out.push('\n');
        }
    }
    out.push('\n');
}

// ---- docx ----

#[derive(Default)]
struct Docx {
    out: String,
    runs: Vec<(String, bool, bool)>,
    in_ppr: bool,
    in_run: bool,
    in_t: bool,
    bold: bool,
    italic: bool,
    heading: usize,
    list: bool,
    last_list: bool,
    tbl_depth: usize,
    rows: Vec<Vec<String>>,
    row: Vec<String>,
    cell: Vec<String>,
}

fn flag_on(e: &BytesStart) -> bool {
    !matches!(attr(e, "val").as_deref(), Some("0" | "false" | "off"))
}

fn heading_level(style: &str) -> usize {
    let s: String = style
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    if s == "title" {
        return 1;
    }
    s.strip_prefix("heading")
        .and_then(|n| n.parse::<usize>().ok())
        .filter(|n| (1..=6).contains(n))
        .unwrap_or(0)
}

impl Docx {
    fn push_run(&mut self, t: &str) {
        let (b, i) = (self.bold, self.italic);
        match self.runs.last_mut() {
            Some((s, rb, ri)) if *rb == b && *ri == i => s.push_str(t),
            _ => self.runs.push((t.to_string(), b, i)),
        }
    }

    fn paragraph_text(&mut self) -> String {
        let plain = self.heading > 0;
        let mut s = String::new();
        for (t, b, i) in std::mem::take(&mut self.runs) {
            let core = t.trim();
            if plain || core.is_empty() || (!b && !i) {
                s.push_str(&t);
                continue;
            }
            let lead = &t[..t.len() - t.trim_start().len()];
            let trail = &t[t.trim_end().len()..];
            let marks = match (b, i) {
                (true, true) => "**_",
                (true, false) => "**",
                _ => "_",
            };
            s.push_str(lead);
            s.push_str(marks);
            s.push_str(core);
            s.extend(marks.chars().rev());
            s.push_str(trail);
        }
        s.trim().to_string()
    }

    fn end_paragraph(&mut self) {
        let text = self.paragraph_text();
        if text.is_empty() {
            return;
        }
        if self.tbl_depth > 0 {
            self.cell.push(text.replace('\n', " "));
        } else if self.heading > 0 {
            self.block(&format!(
                "{} {}",
                "#".repeat(self.heading),
                text.replace('\n', " ")
            ));
        } else if self.list {
            self.out.push_str("- ");
            self.out.push_str(&text.replace('\n', " "));
            self.out.push('\n');
            self.last_list = true;
        } else {
            self.block(&text);
        }
    }

    fn block(&mut self, s: &str) {
        if self.last_list {
            self.out.push('\n');
        }
        self.out.push_str(s);
        self.out.push_str("\n\n");
        self.last_list = false;
    }

    fn end_table(&mut self) {
        if self.last_list {
            self.out.push('\n');
            self.last_list = false;
        }
        let rows = std::mem::take(&mut self.rows);
        push_table(&mut self.out, &rows);
    }

    /// Returns false once the output is past `limit`.
    fn event(&mut self, ev: Ev, limit: usize) -> bool {
        match ev {
            Ev::Start(e) => match e.local_name().as_ref() {
                "p" => {
                    self.runs.clear();
                    self.heading = 0;
                    self.list = false;
                    self.in_ppr = false;
                }
                "pPr" => self.in_ppr = true,
                "pStyle" if self.in_ppr => {
                    self.heading = attr(e, "val").map_or(0, |v| heading_level(&v));
                }
                "numPr" if self.in_ppr => self.list = true,
                "r" => {
                    self.in_run = true;
                    self.bold = false;
                    self.italic = false;
                }
                "b" if self.in_run => self.bold = flag_on(e),
                "i" if self.in_run => self.italic = flag_on(e),
                "t" if self.in_run => self.in_t = true,
                "tab" if self.in_run => self.push_run(" "),
                "br" | "cr" if self.in_run => self.push_run("\n"),
                "tbl" => {
                    self.tbl_depth += 1;
                    if self.tbl_depth == 1 {
                        self.rows.clear();
                    }
                }
                "tr" if self.tbl_depth == 1 => self.row.clear(),
                "tc" if self.tbl_depth == 1 => self.cell.clear(),
                _ => {}
            },
            Ev::End(name) => match name {
                "pPr" => self.in_ppr = false,
                "r" => self.in_run = false,
                "t" => self.in_t = false,
                "p" => self.end_paragraph(),
                "tc" if self.tbl_depth == 1 => {
                    let c = self.cell.join(" ");
                    self.row.push(c);
                }
                "tr" if self.tbl_depth == 1 => {
                    let r = std::mem::take(&mut self.row);
                    self.rows.push(r);
                }
                "tbl" => {
                    self.tbl_depth = self.tbl_depth.saturating_sub(1);
                    if self.tbl_depth == 0 {
                        self.end_table();
                    }
                }
                _ => {}
            },
            Ev::Text(t) => {
                if self.in_t {
                    self.push_run(&md_escape(t));
                }
            }
        }
        self.out.len() <= limit
    }
}

fn docx(zip: &mut Zip, rd: &mut Rd, limit: usize) -> Result<String, Error> {
    let xml = read_part(zip, rd, "word/document.xml")?;
    let mut d = Docx::default();
    walk(&xml, rd, |ev| d.event(ev, limit))?;
    Ok(d.out.trim_end().to_string())
}

// ---- pptx ----

fn pptx(zip: &mut Zip, rd: &mut Rd, limit: usize) -> Result<String, Error> {
    let mut slides = Vec::new();
    if let Some(pres) = read_part_opt(zip, rd, "ppt/presentation.xml")? {
        let rels = part_rels(zip, rd, "ppt/presentation.xml")?;
        walk(&pres, rd, |ev| {
            if let Ev::Start(e) = ev
                && e.local_name().as_ref() == "sldId"
                && let Some(t) = rel_id(e).and_then(|id| rel_target(&rels, &id))
            {
                slides.push(t);
            }
            true
        })?;
        slides.retain(|s| zip.by_name(s).is_ok());
    }
    if slides.is_empty() {
        slides = numbered_parts(zip, "ppt/slides/slide");
    }
    let mut out = String::new();
    for (n, name) in slides.iter().enumerate() {
        let text = match read_part(zip, rd, name).and_then(|xml| slide_text(&xml, rd)) {
            Err(Error::TooLarge) if !out.is_empty() => {
                out.push_str(CUT_NOTE);
                break;
            }
            r => r?,
        };
        out.push_str(&format!("## Slide {}\n\n", n + 1));
        out.push_str(&text);
        if out.len() > limit {
            break;
        }
    }
    Ok(out.trim_end().to_string())
}

/// Paragraph text of one slide, title placeholder first.
fn slide_text(xml: &[u8], rd: &mut Rd) -> Result<String, Error> {
    let (mut title, mut body) = (Vec::<String>::new(), Vec::<String>::new());
    let (mut in_sp, mut is_title, mut in_t) = (false, false, false);
    let mut cur = String::new();
    walk(xml, rd, |ev| {
        match ev {
            Ev::Start(e) => match e.local_name().as_ref() {
                "sp" => (in_sp, is_title) = (true, false),
                "ph" if in_sp => {
                    is_title = matches!(attr(e, "type").as_deref(), Some("title" | "ctrTitle"));
                }
                "p" => cur.clear(),
                "t" => in_t = true,
                "br" | "tab" => cur.push(' '),
                _ => {}
            },
            Ev::End(name) => match name {
                "sp" => (in_sp, is_title) = (false, false),
                "t" => in_t = false,
                "p" => {
                    let s = cur.trim().to_string();
                    if !s.is_empty() {
                        if is_title { &mut title } else { &mut body }.push(s);
                    }
                }
                _ => {}
            },
            Ev::Text(t) if in_t => cur.push_str(&md_escape(t)),
            Ev::Text(_) => {}
        }
        true
    })?;
    let mut out = String::new();
    for p in title.iter().chain(&body) {
        out.push_str(p);
        out.push_str("\n\n");
    }
    Ok(out)
}

// ---- xlsx ----

fn shared_strings(xml: &[u8], rd: &mut Rd) -> Result<Vec<String>, Error> {
    let mut v = Vec::new();
    let (mut cur, mut in_t, mut phonetic) = (String::new(), false, 0usize);
    walk(xml, rd, |ev| {
        match ev {
            Ev::Start(e) => match e.local_name().as_ref() {
                "si" => cur.clear(),
                "rPh" => phonetic += 1,
                "t" => in_t = true,
                _ => {}
            },
            Ev::End(name) => match name {
                "t" => in_t = false,
                "rPh" => phonetic = phonetic.saturating_sub(1),
                "si" => v.push(std::mem::take(&mut cur)),
                _ => {}
            },
            Ev::Text(t) if in_t && phonetic == 0 => cur.push_str(t),
            Ev::Text(_) => {}
        }
        true
    })?;
    Ok(v)
}

/// Zero-based column of a cell reference like "BC12".
fn column_of(r: &str) -> Option<usize> {
    let mut n = 0usize;
    let mut any = false;
    for c in r.chars().take_while(char::is_ascii_alphabetic) {
        let d = (c.to_ascii_uppercase() as u8 - b'A' + 1) as usize;
        n = n.checked_mul(26)?.checked_add(d)?;
        any = true;
    }
    any.then(|| n - 1)
}

/// The rows (empty rows skipped) and whether more rows were cut off.
fn sheet_rows(
    xml: &[u8],
    strings: &[String],
    rd: &mut Rd,
) -> Result<(Vec<Vec<String>>, bool), Error> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut truncated = false;
    let mut row: Vec<String> = Vec::new();
    let (mut col, mut kind) = (0usize, String::new());
    let (mut in_v, mut in_t, mut in_is) = (false, false, false);
    let mut val = String::new();
    walk(xml, rd, |ev| {
        match ev {
            Ev::Start(e) => match e.local_name().as_ref() {
                "row" => row.clear(),
                "c" => {
                    col = attr(e, "r")
                        .and_then(|r| column_of(&r))
                        .unwrap_or(row.len());
                    kind = attr(e, "t").unwrap_or_default();
                    val.clear();
                }
                "v" => in_v = true,
                "is" => in_is = true,
                "t" if in_is => in_t = true,
                _ => {}
            },
            Ev::End(name) => match name {
                "v" => in_v = false,
                "t" => in_t = false,
                "is" => in_is = false,
                "c" if col < MAX_COLS => {
                    let text = match kind.as_str() {
                        "s" => val
                            .trim()
                            .parse::<usize>()
                            .ok()
                            .and_then(|i| strings.get(i))
                            .cloned()
                            .unwrap_or_default(),
                        "b" => (if val.trim() == "1" { "TRUE" } else { "FALSE" }).to_string(),
                        _ => val.clone(),
                    };
                    if row.len() <= col {
                        row.resize(col + 1, String::new());
                    }
                    row[col] = md_escape(&text);
                }
                "row" if row.iter().any(|c| !c.trim().is_empty()) => {
                    if rows.len() >= MAX_ROWS {
                        truncated = true;
                        return false;
                    }
                    rows.push(std::mem::take(&mut row));
                }
                _ => {}
            },
            Ev::Text(t) if in_v || in_t => val.push_str(t),
            Ev::Text(_) => {}
        }
        true
    })?;
    Ok((rows, truncated))
}

fn xlsx(zip: &mut Zip, rd: &mut Rd, limit: usize) -> Result<String, Error> {
    let strings = match read_part_opt(zip, rd, "xl/sharedStrings.xml")? {
        Some(x) => shared_strings(&x, rd)?,
        None => Vec::new(),
    };
    // (name, part) in workbook order.
    let mut sheets: Vec<(String, String)> = Vec::new();
    if let Some(wb) = read_part_opt(zip, rd, "xl/workbook.xml")? {
        let rels = part_rels(zip, rd, "xl/workbook.xml")?;
        walk(&wb, rd, |ev| {
            if let Ev::Start(e) = ev
                && e.local_name().as_ref() == "sheet"
                && let (Some(name), Some(t)) =
                    (attr(e, "name"), rel_id(e).and_then(|id| rel_target(&rels, &id)))
            {
                sheets.push((name, t));
            }
            true
        })?;
        sheets.retain(|(_, p)| zip.by_name(p).is_ok());
    }
    if sheets.is_empty() {
        sheets = numbered_parts(zip, "xl/worksheets/sheet")
            .into_iter()
            .enumerate()
            .map(|(i, p)| (format!("Sheet{}", i + 1), p))
            .collect();
    }
    let mut out = String::new();
    for (name, part) in &sheets {
        let (rows, truncated) =
            match read_part(zip, rd, part).and_then(|xml| sheet_rows(&xml, &strings, rd)) {
                Err(Error::TooLarge) if !out.is_empty() => {
                    out.push_str(CUT_NOTE);
                    break;
                }
                r => r?,
            };
        out.push_str(&format!("## {}\n\n", cell_text(&md_escape(name))));
        push_table(&mut out, &rows);
        if truncated {
            out.push_str(&format!("_Showing the first {MAX_ROWS} rows._\n\n"));
        }
        if out.len() > limit {
            break;
        }
    }
    Ok(out.trim_end().to_string())
}
