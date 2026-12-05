//! Word documents (.docx) as a model for the paged view: paragraphs and tables with their
//! styles resolved (document defaults, the `basedOn` chain, numbering, direct formatting), list
//! markers numbered, inline images, page breaks, the page size and margins of the last section,
//! and its default header and footer. `preview_ui` turns it into an attributed string and pages.
//!
//! The body is read one top-level block at a time (a paragraph or a table as a small tree of
//! its own), so memory follows the largest block, not the document. Everything is bounded: the
//! package budget (bytes inflated, elements walked), the blocks, spans and text kept, table
//! nesting, rows and columns, the images and their bytes, and every chain that could loop
//! (`basedOn`, numbering style links).

use super::dom::{Dom, El, each_at_depth};
use super::{
    Budget, Rd, Rel, Zip, face, open_package, part_rels, read_part, read_part_capped, rel_by_id,
    short_id, theme_fonts,
};
use crate::{Cancel, Error};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::path::Path;
use std::sync::Arc;

pub type Rgb = [u8; 3];

/// Tables nested deeper than this have their text flattened into the enclosing cell.
pub const MAX_TABLE_DEPTH: usize = 4;
/// Elements of one top-level block (a huge table stops the document there).
const MAX_BLOCK_NODES: usize = 400_000;
/// Elements of styles, numbering, theme, header and footer parts.
const MAX_PART_NODES: usize = 400_000;
/// Spans (runs of text, tabs, breaks, images) kept in all.
const MAX_SPANS: usize = 400_000;
/// Text bytes kept in all.
const MAX_TEXT: usize = 8 << 20;
const MAX_IMAGES: usize = 256;
/// Image bytes kept in all, and per image.
const MAX_IMAGE_BYTES: u64 = 64 << 20;
const MAX_IMAGE_PART: u64 = 24 << 20;
const MAX_ROWS: usize = 5_000;
const MAX_COLS: usize = 64;
/// List marker text kept, in characters.
const MAX_MARKER: usize = 64;
/// Links followed in a `basedOn` chain and in numbering style links.
const MAX_CHAIN: usize = 16;
const MAX_NUM_LINKS: usize = 8;
const MAX_RUN_STYLES: usize = 16_384;
/// Nesting of block containers (content controls, custom XML) followed.
const MAX_CONTAINER_DEPTH: usize = 16;
/// Largest page side, in points (PDF's own limit is 14,400).
const MAX_PAGE: f64 = 14_400.0;
const EMU_PER_PT: f64 = 12_700.0;

#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// Top-level blocks read at most (the pane needs only the first page).
    pub max_blocks: usize,
    pub budget: Budget,
    /// Largest part read (the pane keeps its transient memory small).
    pub part_cap: u64,
}

impl Options {
    pub const VIEWER: Options = Options {
        max_blocks: 200_000,
        budget: Budget::PAGES,
        part_cap: 64 << 20,
    };
    pub const PANE: Options = Options {
        max_blocks: 300,
        budget: Budget::DEFAULT,
        part_cap: 16 << 20,
    };
}

/// Page size and margins, in points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Page {
    pub width: f64,
    pub height: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
    pub left: f64,
    /// Distance of the header from the top edge, and of the footer from the bottom edge.
    pub header: f64,
    pub footer: f64,
}

impl Default for Page {
    /// US Letter with 1" margins, Word's own default.
    fn default() -> Page {
        Page {
            width: 612.0,
            height: 792.0,
            top: 72.0,
            right: 72.0,
            bottom: 72.0,
            left: 72.0,
            header: 36.0,
            footer: 36.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
    Justify,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LineSpacing {
    /// A multiple of single spacing.
    Multiple(f64),
    Exact(f64),
    AtLeast(f64),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParaStyle {
    pub before: f64,
    pub after: f64,
    pub line: LineSpacing,
    pub left: f64,
    pub right: f64,
    /// First-line indent relative to `left` (negative: hanging).
    pub first_line: f64,
    pub align: Align,
    pub shading: Option<Rgb>,
    pub page_break_before: bool,
    pub keep_with_next: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Vert {
    Baseline,
    Super,
    Sub,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RunStyle {
    /// The face named in the document (substitution for missing fonts is the renderer's);
    /// shared, at most 128 bytes.
    pub font: Arc<str>,
    pub half_points: u32,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub color: Option<Rgb>,
    pub highlight: Option<Rgb>,
    pub vert: Vert,
}

impl RunStyle {
    pub fn points(&self) -> f64 {
        f64::from(self.half_points) / 2.0
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Inline {
    Text(String),
    Tab,
    LineBreak,
    PageBreak,
    /// The current page's number (a PAGE field).
    PageNumber,
    /// `image` indexes `Document::images`; size in points.
    Image {
        image: usize,
        width: f64,
        height: f64,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    /// Index into `Document::styles`.
    pub style: u32,
    pub inline: Inline,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Paragraph {
    pub style: ParaStyle,
    /// List marker ("1.", "•") and its run style; a tab follows it.
    pub marker: Option<(String, u32)>,
    /// Run style of the paragraph mark (sizes an empty paragraph).
    pub mark: u32,
    pub spans: Vec<Span>,
    /// A section ends here and the next one starts on a new page.
    pub break_after: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Cell {
    pub column: usize,
    pub col_span: usize,
    pub row_span: usize,
    /// Covered by a vertically merged cell above (not drawn).
    pub merged: bool,
    pub shading: Option<Rgb>,
    pub blocks: Vec<Block>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Table {
    /// Grid column widths, points.
    pub columns: Vec<f64>,
    pub rows: Vec<Vec<Cell>>,
    pub borders: bool,
    pub indent: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Para(Paragraph),
    Table(Table),
}

#[derive(Debug, Clone, Default)]
pub struct Document {
    pub page: Page,
    pub blocks: Vec<Block>,
    pub header: Vec<Paragraph>,
    pub footer: Vec<Paragraph>,
    pub styles: Vec<RunStyle>,
    /// Image part bytes; `None` when it is missing or over a limit.
    pub images: Vec<Option<Vec<u8>>>,
    /// Some of the document was left out (a limit or the budget was reached).
    pub truncated: bool,
}

/// Read a .docx into the paged-view model.
pub fn read(path: &Path, opts: &Options, cancel: &Cancel) -> Result<Document, Error> {
    let mut rd = Rd::new(opts.budget, cancel);
    rd.part_cap = opts.part_cap;
    let mut zip = open_package(path, &rd)?;
    if zip.by_name("word/document.xml").is_err() {
        return Err(Error::Unsupported);
    }
    let main = "word/document.xml";
    let rels = part_rels(&mut zip, &mut rd, main)?;
    let part = |kind: &str| {
        rels.iter()
            .find(|r| r.kind == kind && !r.external)
            .map(|r| r.target.clone())
    };
    let styles = load(&mut zip, &mut rd, part("styles"))?;
    let numbering = load(&mut zip, &mut rd, part("numbering"))?;
    let theme = load(&mut zip, &mut rd, part("theme"))?;
    let fonts = theme
        .as_ref()
        .and_then(Dom::root)
        .map(theme_fonts)
        .unwrap_or_default();
    let xml = read_part(&mut zip, &mut rd, main)?;
    let ctx = Ctx::new(styles.as_ref(), numbering.as_ref(), fonts);
    let mut b = Build {
        ctx: &ctx,
        rels: rels.clone(),
        doc: Document::default(),
        style_ids: HashMap::new(),
        counters: HashMap::new(),
        images: Vec::new(),
        image_ids: HashMap::new(),
        spans: 0,
        text: 0,
        full: false,
        cancel: cancel.clone(),
        ticks: 0,
        cancelled: false,
    };
    // Last section: page size, margins, header and footer.
    let sect = last_sect(&xml, &mut rd)?;
    let mut hf_parts = (None, None);
    if let Some(root) = sect.as_ref().and_then(Dom::root) {
        b.doc.page = page_setup(root);
        hf_parts = (
            hf_target(root, "headerReference", &rels),
            hf_target(root, "footerReference", &rels),
        );
    }
    let mut blocks = 0usize;
    let walked = each_at_depth(&xml, &mut rd, 2, MAX_BLOCK_NODES, |dom| {
        let Some(root) = dom.root() else {
            return Ok(true);
        };
        let mut out = Vec::new();
        b.container(root, &mut out);
        blocks += 1;
        b.doc.blocks.extend(out);
        if b.full || blocks >= opts.max_blocks {
            b.doc.truncated |= b.full || blocks >= opts.max_blocks;
            return Ok(false);
        }
        Ok(true)
    });
    match walked {
        Ok(()) => {}
        // Over a budget part-way: keep what was read.
        Err(Error::TooLarge) if !b.doc.blocks.is_empty() => b.doc.truncated = true,
        Err(e) => return Err(e),
    }
    if b.cancelled {
        return Err(Error::Cancelled);
    }
    drop(xml);
    for (which, target) in [(0, hf_parts.0), (1, hf_parts.1)] {
        let Some(target) = target else { continue };
        let Some(dom) = load(&mut zip, &mut rd, Some(target.clone()))? else {
            continue;
        };
        let Some(root) = dom.root() else { continue };
        let rels = part_rels(&mut zip, &mut rd, &target)?;
        let saved = std::mem::replace(&mut b.rels, rels);
        let mut out = Vec::new();
        b.container(root, &mut out);
        b.rels = saved;
        let mut paras = flatten(out);
        b.doc.truncated |= cap_text(&mut paras, MAX_BAND_TEXT);
        if which == 0 {
            b.doc.header = paras;
        } else {
            b.doc.footer = paras;
        }
    }
    let Build {
        mut doc, images, ..
    } = b;
    doc.images = load_images(&mut zip, &mut rd, &images)?;
    // Relationships dropped anywhere (body, header, footer) leave the document incomplete.
    doc.truncated |= rd.truncated;
    if doc.styles.is_empty() {
        doc.styles.push(ctx.base_run(None).resolve());
    }
    Ok(doc)
}

/// Text kept in the header, and in the footer (drawn on every page).
const MAX_BAND_TEXT: usize = 64 << 10;

/// Keep at most `max` bytes of text in `paras` (later text is cut); true when anything was
/// cut.
fn cap_text(paras: &mut [Paragraph], max: usize) -> bool {
    let mut left = max;
    let mut cut = false;
    for p in paras.iter_mut() {
        p.spans.retain_mut(|s| {
            let Inline::Text(t) = &mut s.inline else { return true };
            if t.len() <= left {
                left -= t.len();
                return true;
            }
            cut = true;
            let mut end = left;
            while !t.is_char_boundary(end) {
                end -= 1;
            }
            t.truncate(end);
            left -= end;
            !t.is_empty()
        });
    }
    cut
}

/// A part's tree, or None when there is no such part.
fn load(zip: &mut Zip, rd: &mut Rd, name: Option<String>) -> Result<Option<Dom>, Error> {
    let Some(name) = name else { return Ok(None) };
    if zip.by_name(&name).is_err() {
        return Ok(None);
    }
    let xml = read_part(zip, rd, &name)?;
    Dom::parse(&xml, rd, MAX_PART_NODES).map(Some)
}

/// Image bytes in order of first use; a missing part, an over-size one or one past the totals
/// is `None` (drawn as nothing).
fn load_images(zip: &mut Zip, rd: &mut Rd, names: &[String]) -> Result<Vec<Option<Vec<u8>>>, Error> {
    let mut left = MAX_IMAGE_BYTES;
    let mut out = Vec::with_capacity(names.len());
    for n in names {
        rd.check()?;
        let size = zip.by_name(n).map(|f| f.size()).ok();
        let data = match size {
            Some(s) if s <= MAX_IMAGE_PART.min(left) => {
                match read_part_capped(zip, rd, n, MAX_IMAGE_PART.min(left)) {
                    Ok(d) => Some(d),
                    Err(Error::Cancelled) => return Err(Error::Cancelled),
                    Err(_) => None,
                }
            }
            _ => None,
        };
        if let Some(d) = &data {
            left = left.saturating_sub(d.len() as u64);
        }
        out.push(data);
    }
    Ok(out)
}

/// The tree of the document's last `sectPr` (the body's own, which sets the page size), found
/// by searching from the end so the pane need not read the whole body. Linear: each candidate
/// looks back over a short prefix only, and `cancel` is checked as it goes.
fn last_sect(xml: &[u8], rd: &mut Rd) -> Result<Option<Dom>, Error> {
    const OPEN: &[u8] = b"sectPr";
    /// Longest namespace prefix looked back over (`w:` in practice).
    const MAX_PREFIX: usize = 32;
    let byte = |i: usize| xml.get(i).copied().unwrap_or(0);
    for (n, at) in memchr::memmem::rfind_iter(xml, OPEN).enumerate() {
        if n % 1024 == 1023 {
            rd.check()?;
        }
        // `<w:sectPr` (any short prefix): back up over the prefix to the '<'.
        let floor = at.saturating_sub(MAX_PREFIX);
        let mut s = at;
        while s > floor && (byte(s - 1).is_ascii_alphanumeric() || byte(s - 1) == b':') {
            s -= 1;
        }
        if s == 0 || byte(s - 1) != b'<' {
            continue;
        }
        let start = s - 1;
        let after = at + OPEN.len();
        if !matches!(byte(after), b' ' | b'>' | b'\t' | b'\r' | b'\n' | b'/') {
            continue;
        }
        // Its end: a self-closing start tag, or the close tag (sections do not nest).
        let tail = xml.get(after..).unwrap_or(&[]);
        let Some(gt) = memchr::memchr(b'>', tail).map(|i| after + i) else {
            return Ok(None);
        };
        let close = if byte(gt.saturating_sub(1)) == b'/' {
            gt + 1
        } else {
            match memchr::memmem::find(xml.get(gt..).unwrap_or(&[]), b"sectPr>") {
                Some(i) => gt + i + b"sectPr>".len(),
                None => return Ok(None),
            }
        };
        let Some(piece) = xml.get(start..close) else {
            return Ok(None);
        };
        return match Dom::parse(piece, rd, 4_096) {
            Ok(d) => Ok(Some(d)),
            Err(Error::Cancelled) => Err(Error::Cancelled),
            Err(_) => Ok(None),
        };
    }
    Ok(None)
}

fn twips(v: f64) -> f64 {
    v / 20.0
}

fn page_setup(sect: El) -> Page {
    let mut p = Page::default();
    if let Some(sz) = sect.kid("pgSz") {
        if let Some(w) = sz.num("w") {
            p.width = twips(w);
        }
        if let Some(h) = sz.num("h") {
            p.height = twips(h);
        }
    }
    if let Some(m) = sect.kid("pgMar") {
        let get = |k: &str, d: f64| m.num(k).map(|v| twips(v).abs()).unwrap_or(d);
        p.top = get("top", p.top);
        p.right = get("right", p.right);
        p.bottom = get("bottom", p.bottom);
        p.left = get("left", p.left);
        p.header = get("header", p.header);
        p.footer = get("footer", p.footer);
    }
    sane_page(p)
}

/// Clamp a page to sizes a PDF can hold, with room left for text.
fn sane_page(mut p: Page) -> Page {
    let d = Page::default();
    if !(p.width.is_finite() && p.width >= 72.0) {
        p.width = d.width;
    }
    if !(p.height.is_finite() && p.height >= 72.0) {
        p.height = d.height;
    }
    p.width = p.width.min(MAX_PAGE);
    p.height = p.height.min(MAX_PAGE);
    for v in [
        &mut p.top,
        &mut p.right,
        &mut p.bottom,
        &mut p.left,
        &mut p.header,
        &mut p.footer,
    ] {
        if !v.is_finite() {
            *v = 72.0;
        }
        *v = v.clamp(0.0, MAX_PAGE);
    }
    if p.left + p.right > p.width - 36.0 {
        p.left = p.width * 0.1;
        p.right = p.width * 0.1;
    }
    if p.top + p.bottom > p.height - 36.0 {
        p.top = p.height * 0.1;
        p.bottom = p.height * 0.1;
    }
    p
}

/// The part of the section's default header (or footer), else its first.
fn hf_target(sect: El, which: &str, rels: &[Rel]) -> Option<String> {
    let refs: Vec<El> = sect.kids().filter(|k| k.is(which)).collect();
    let pick = refs
        .iter()
        .find(|r| r.attr("type").is_none_or(|t| t == "default"))
        .or(refs.first())?;
    rel_by_id(rels, pick.rid("id")?).map(|r| r.target.clone())
}

/// Paragraphs only (header and footer tables are flattened).
fn flatten(blocks: Vec<Block>) -> Vec<Paragraph> {
    let mut out = Vec::new();
    let mut stack = vec![blocks.into_iter()];
    while let Some(it) = stack.last_mut() {
        match it.next() {
            Some(Block::Para(p)) => out.push(p),
            Some(Block::Table(t)) => {
                let cells: Vec<Block> = t
                    .rows
                    .into_iter()
                    .flatten()
                    .flat_map(|c| c.blocks)
                    .collect();
                if stack.len() <= MAX_TABLE_DEPTH + 1 {
                    stack.push(cells.into_iter());
                }
            }
            None => {
                stack.pop();
            }
        }
    }
    out
}

fn hex(v: Option<&str>) -> Option<Rgb> {
    let v = v?;
    if v.len() != 6 {
        return None;
    }
    let n = u32::from_str_radix(v, 16).ok()?;
    Some([(n >> 16) as u8, (n >> 8) as u8, n as u8])
}

fn highlight(name: &str) -> Option<Rgb> {
    Some(match name {
        "yellow" => [255, 255, 0],
        "green" => [0, 255, 0],
        "cyan" => [0, 255, 255],
        "magenta" => [255, 0, 255],
        "blue" => [0, 0, 255],
        "red" => [255, 0, 0],
        "darkBlue" => [0, 0, 139],
        "darkCyan" => [0, 139, 139],
        "darkGreen" => [0, 100, 0],
        "darkMagenta" => [139, 0, 139],
        "darkRed" => [139, 0, 0],
        "darkYellow" => [128, 128, 0],
        "darkGray" => [169, 169, 169],
        "lightGray" => [211, 211, 211],
        "black" => [0, 0, 0],
        "white" => [255, 255, 255],
        _ => return None,
    })
}

// ---- properties ----

#[derive(Debug, Clone, Default)]
struct RProps {
    font: Option<Arc<str>>,
    size: Option<u32>,
    bold: Option<bool>,
    italic: Option<bool>,
    underline: Option<bool>,
    strike: Option<bool>,
    caps: Option<bool>,
    vanish: Option<bool>,
    color: Option<Option<Rgb>>,
    highlight: Option<Option<Rgb>>,
    vert: Option<Vert>,
}

/// `dst` takes every property `src` sets (applying a cached delta = applying its elements).
macro_rules! merge {
    ($dst:expr, $src:expr, $($f:ident),*) => {
        $(if $src.$f.is_some() { $dst.$f = $src.$f.clone(); })*
    };
}

impl RProps {
    fn merge(&mut self, o: &RProps) {
        merge!(self, o, font, size, bold, italic, underline, strike, caps, vanish, color, highlight, vert);
    }

    fn apply(&mut self, r: Option<El>, fonts: &(Arc<str>, Arc<str>)) {
        let Some(r) = r else { return };
        for k in r.kids() {
            match k.name() {
                "rFonts" => {
                    let theme = k.attr("asciiTheme").or(k.attr("hAnsiTheme"));
                    if let Some(t) = theme {
                        let f = if t.starts_with("major") {
                            &fonts.0
                        } else {
                            &fonts.1
                        };
                        if !f.is_empty() {
                            self.font = Some(f.clone());
                        }
                    } else if let Some(f) = k.attr("ascii").or(k.attr("hAnsi")).and_then(face) {
                        self.font = Some(Arc::from(f));
                    }
                }
                "sz" => {
                    if let Some(v) = k.num("val") {
                        self.size = Some(v.clamp(2.0, 3276.0) as u32);
                    }
                }
                "b" => self.bold = Some(k.on()),
                "i" => self.italic = Some(k.on()),
                "caps" => self.caps = Some(k.on()),
                "strike" | "dstrike" => self.strike = Some(k.on()),
                "vanish" => self.vanish = Some(k.on()),
                "u" => self.underline = Some(!matches!(k.attr("val"), Some("none"))),
                "color" => self.color = Some(hex(k.attr("val"))),
                "highlight" => self.highlight = Some(k.attr("val").and_then(highlight)),
                "shd" => {
                    if let Some(f) = hex(k.attr("fill")) {
                        self.highlight = Some(Some(f));
                    }
                }
                "vertAlign" => {
                    self.vert = Some(match k.attr("val") {
                        Some("superscript") => Vert::Super,
                        Some("subscript") => Vert::Sub,
                        _ => Vert::Baseline,
                    })
                }
                _ => {}
            }
        }
    }

    fn resolve(&self) -> RunStyle {
        RunStyle {
            font: self.font.clone().unwrap_or_else(|| Arc::from("Times New Roman")),
            half_points: self.size.unwrap_or(20),
            bold: self.bold.unwrap_or(false),
            italic: self.italic.unwrap_or(false),
            underline: self.underline.unwrap_or(false),
            strike: self.strike.unwrap_or(false),
            color: self.color.flatten(),
            highlight: self.highlight.flatten(),
            vert: self.vert.unwrap_or(Vert::Baseline),
        }
    }
}

#[derive(Debug, Clone, Default)]
struct PProps {
    before: Option<f64>,
    after: Option<f64>,
    line: Option<LineSpacing>,
    left: Option<f64>,
    right: Option<f64>,
    first: Option<f64>,
    align: Option<Align>,
    shading: Option<Option<Rgb>>,
    page_break_before: Option<bool>,
    keep: Option<bool>,
    num: Option<(String, u8)>,
    sect: bool,
}

fn indent(v: f64) -> f64 {
    twips(v).clamp(-2000.0, 2000.0)
}

impl PProps {
    fn merge(&mut self, o: &PProps) {
        merge!(self, o, before, after, line, left, right, first, align, shading, page_break_before, keep, num);
        self.sect |= o.sect;
    }

    fn apply(&mut self, p: Option<El>) {
        let Some(p) = p else { return };
        for k in p.kids() {
            match k.name() {
                "spacing" => {
                    if let Some(v) = k.num("before") {
                        self.before = Some(indent(v).max(0.0));
                    }
                    if let Some(v) = k.num("after") {
                        self.after = Some(indent(v).max(0.0));
                    }
                    if let Some(v) = k.num("line") {
                        self.line = Some(match k.attr("lineRule") {
                            Some("exact") => LineSpacing::Exact(indent(v).abs().max(1.0)),
                            Some("atLeast") => LineSpacing::AtLeast(indent(v).abs()),
                            _ => LineSpacing::Multiple((v / 240.0).clamp(0.25, 10.0)),
                        });
                    }
                }
                "ind" => {
                    if let Some(v) = k.num("left").or(k.num("start")) {
                        self.left = Some(indent(v));
                    }
                    if let Some(v) = k.num("right").or(k.num("end")) {
                        self.right = Some(indent(v));
                    }
                    if let Some(v) = k.num("hanging") {
                        self.first = Some(-indent(v));
                    } else if let Some(v) = k.num("firstLine").or(k.num("first-line")) {
                        self.first = Some(indent(v));
                    }
                }
                "jc" => {
                    self.align = Some(match k.attr("val") {
                        Some("center") => Align::Center,
                        Some("right" | "end") => Align::Right,
                        Some("both" | "distribute") => Align::Justify,
                        _ => Align::Left,
                    })
                }
                "shd" => self.shading = Some(hex(k.attr("fill"))),
                "pageBreakBefore" => self.page_break_before = Some(k.on()),
                "keepNext" => self.keep = Some(k.on()),
                "numPr" => {
                    let lvl = k
                        .kid("ilvl")
                        .and_then(|l| l.num("val"))
                        .map(|v| v.clamp(0.0, 8.0) as u8);
                    match k.kid("numId").and_then(|n| n.attr("val")).and_then(short_id) {
                        Some(id) => self.num = Some((id.to_string(), lvl.unwrap_or(0))),
                        None => {
                            if let (Some((_, l)), Some(v)) = (self.num.as_mut(), lvl) {
                                *l = v;
                            }
                        }
                    }
                }
                "sectPr" => self.sect = true,
                _ => {}
            }
        }
    }

    fn resolve(&self) -> ParaStyle {
        ParaStyle {
            before: self.before.unwrap_or(0.0),
            after: self.after.unwrap_or(0.0),
            line: self.line.unwrap_or(LineSpacing::Multiple(1.0)),
            left: self.left.unwrap_or(0.0),
            right: self.right.unwrap_or(0.0),
            first_line: self.first.unwrap_or(0.0),
            align: self.align.unwrap_or(Align::Left),
            shading: self.shading.flatten(),
            page_break_before: self.page_break_before.unwrap_or(false),
            keep_with_next: self.keep.unwrap_or(false),
        }
    }
}

// ---- styles and numbering ----

/// What the body needs from styles.xml, numbering.xml and the theme.
struct Ctx<'d> {
    styles: HashMap<&'d str, El<'d>>,
    default_para: Option<El<'d>>,
    def_p: Option<El<'d>>,
    def_r: Option<El<'d>>,
    nums: HashMap<&'d str, El<'d>>,
    abstracts: HashMap<&'d str, El<'d>>,
    fonts: (Arc<str>, Arc<str>),
    // Everything a paragraph or run looks up is resolved once and cached: a style or list
    // definition may hold hundreds of thousands of elements, and thousands of paragraphs use it.
    /// Paragraph style (node index) → its docDefaults + basedOn properties.
    para: RefCell<HashMap<Option<u32>, Rc<StyleProps>>>,
    /// Character style id → the run properties its chain sets.
    chars: RefCell<HashMap<String, Rc<RProps>>>,
    /// (numId, ilvl) → the resolved level.
    levels: RefCell<HashMap<LevelKey, Option<Rc<Level>>>>,
    /// Abstract numbering id → its first `lvl` element per level 0–8.
    abs_levels: RefCell<HashMap<String, [Option<u32>; 9]>>,
    /// Table style id → whether its chain sets borders.
    borders: RefCell<HashMap<String, bool>>,
}

/// A paragraph style's paragraph and run properties.
type StyleProps = (PProps, RProps);
/// (numId, ilvl).
type LevelKey = (String, u8);

/// A numbering level, resolved once.
struct Level {
    abs: String,
    start: u32,
    fmt: String,
    text: String,
    font: Option<String>,
    ppr: PProps,
    rpr: RProps,
}

impl<'d> Ctx<'d> {
    fn new(styles: Option<&'d Dom>, numbering: Option<&'d Dom>, fonts: (String, String)) -> Self {
        let fonts = (Arc::from(fonts.0), Arc::from(fonts.1));
        let mut c = Ctx {
            styles: HashMap::new(),
            default_para: None,
            def_p: None,
            def_r: None,
            nums: HashMap::new(),
            abstracts: HashMap::new(),
            fonts,
            para: RefCell::default(),
            chars: RefCell::default(),
            levels: RefCell::default(),
            abs_levels: RefCell::default(),
            borders: RefCell::default(),
        };
        if let Some(root) = styles.and_then(Dom::root) {
            if let Some(d) = root.kid("docDefaults") {
                c.def_p = d.path("pPrDefault/pPr");
                c.def_r = d.path("rPrDefault/rPr");
            }
            for s in root.kids().filter(|k| k.is("style")) {
                let Some(id) = s.attr("styleId") else { continue };
                c.styles.entry(id).or_insert(s);
                if s.attr("type") == Some("paragraph")
                    && matches!(s.attr("default"), Some("1" | "true" | "on"))
                {
                    c.default_para = Some(s);
                }
            }
        }
        if c.default_para.is_none() {
            c.default_para = c.styles.get("Normal").copied();
        }
        if let Some(root) = numbering.and_then(Dom::root) {
            for k in root.kids() {
                match k.name() {
                    "num" => {
                        if let Some(id) = k.attr("numId") {
                            c.nums.entry(id).or_insert(k);
                        }
                    }
                    "abstractNum" => {
                        if let Some(id) = k.attr("abstractNumId") {
                            c.abstracts.entry(id).or_insert(k);
                        }
                    }
                    _ => {}
                }
            }
        }
        c
    }

    /// The `basedOn` chain of a style, root first (loops and long chains are cut).
    fn chain(&self, id: Option<&str>) -> Vec<El<'d>> {
        let mut out: Vec<El<'d>> = Vec::new();
        let mut cur = id;
        while let Some(c) = cur {
            let Some(s) = self.styles.get(c).copied() else { break };
            if out.len() >= MAX_CHAIN || out.iter().any(|o| o.index() == s.index()) {
                break;
            }
            out.push(s);
            cur = s.kid("basedOn").and_then(|b| b.attr("val"));
        }
        out.reverse();
        out
    }

    fn para_style(&self, p: Option<El<'_>>) -> Option<El<'d>> {
        let id = p
            .and_then(|p| p.kid("pStyle"))
            .and_then(|s| s.attr("val"));
        match id.and_then(|i| self.styles.get(i).copied()) {
            Some(s) => Some(s),
            None => self.default_para,
        }
    }

    /// A paragraph style's properties (docDefaults, then its basedOn chain): paragraph and
    /// run properties every paragraph of that style starts from.
    fn para_base(&self, style: Option<El<'d>>) -> Rc<StyleProps> {
        let key = style.map(|s| s.index());
        if let Some(v) = self.para.borrow().get(&key) {
            return v.clone();
        }
        let mut p = PProps::default();
        p.apply(self.def_p);
        let mut r = RProps::default();
        r.apply(self.def_r, &self.fonts);
        for s in self.chain(style.and_then(|s| s.attr("styleId"))) {
            p.apply(s.kid("pPr"));
            r.apply(s.kid("rPr"), &self.fonts);
        }
        let v = Rc::new((p, r));
        self.para.borrow_mut().insert(key, v.clone());
        v
    }

    /// Run properties every run of a paragraph starts from.
    fn base_run(&self, style: Option<El<'d>>) -> RProps {
        self.para_base(style).1.clone()
    }

    /// What a character style's chain sets.
    fn char_style(&self, id: &str) -> Rc<RProps> {
        if let Some(v) = self.chars.borrow().get(id) {
            return v.clone();
        }
        let mut r = RProps::default();
        for s in self.chain(Some(id)) {
            r.apply(s.kid("rPr"), &self.fonts);
        }
        let v = Rc::new(r);
        self.chars.borrow_mut().insert(id.to_string(), v.clone());
        v
    }

    /// Whether a table style's chain sets borders.
    fn style_borders(&self, id: &str, has: impl Fn(Option<El>) -> bool) -> bool {
        if let Some(&v) = self.borders.borrow().get(id) {
            return v;
        }
        let v = self.chain(Some(id)).iter().any(|s| has(s.path("tblPr/tblBorders")));
        self.borders.borrow_mut().insert(id.to_string(), v);
        v
    }

    /// The first `lvl` element of each level 0–8 of an abstract numbering (indexed once).
    fn abs_level(&self, abs: El<'d>, abs_id: &str, ilvl: u8) -> Option<El<'d>> {
        if let Some(l) = self.abs_levels.borrow().get(abs_id) {
            return l.get(ilvl as usize).copied().flatten().map(|i| abs.at(i));
        }
        let mut l = [None; 9];
        for k in abs.kids().filter(|k| k.is("lvl")) {
            if let Some(v) = k.num("ilvl").filter(|v| (0.0..9.0).contains(v))
                && l[v as usize].is_none()
            {
                l[v as usize] = Some(k.index());
            }
        }
        self.abs_levels.borrow_mut().insert(abs_id.to_string(), l);
        l.get(ilvl as usize).copied().flatten().map(|i| abs.at(i))
    }

    /// The numbering level of (numId, ilvl), resolved once: its abstract definition's id, start,
    /// format, text, bullet font and properties. Numbering style links are followed a few hops
    /// at most.
    fn level(&self, num_id: &str, ilvl: u8) -> Option<Rc<Level>> {
        let key = (num_id.to_string(), ilvl);
        if let Some(v) = self.levels.borrow().get(&key) {
            return v.clone();
        }
        let v = self.find_level(num_id, ilvl).map(|(abs, lvl, start)| {
            let mut ppr = PProps::default();
            ppr.apply(lvl.kid("pPr"));
            let mut rpr = RProps::default();
            rpr.apply(lvl.kid("rPr"), &self.fonts);
            let lvl_start = lvl.kid("start").and_then(|s| s.num("val")).map(|v| v.clamp(0.0, 1e6) as u32);
            Rc::new(Level {
                abs: abs.to_string(),
                start: start.or(lvl_start).unwrap_or(1),
                fmt: lvl
                    .kid("numFmt")
                    .and_then(|f| f.attr("val"))
                    .filter(|f| f.len() <= 32)
                    .unwrap_or("decimal")
                    .to_string(),
                // The marker is cut at 64 characters anyway.
                text: lvl
                    .kid("lvlText")
                    .and_then(|t| t.attr("val"))
                    .unwrap_or("")
                    .chars()
                    .take(MAX_MARKER)
                    .collect(),
                font: lvl
                    .path("rPr/rFonts")
                    .and_then(|f| f.attr("ascii").or(f.attr("hAnsi")))
                    .and_then(face)
                    .map(str::to_string),
                ppr,
                rpr,
            })
        });
        self.levels.borrow_mut().insert(key, v.clone());
        v
    }

    fn find_level(&self, num_id: &str, ilvl: u8) -> Option<(&'d str, El<'d>, Option<u32>)> {
        let mut id = num_id.to_string();
        for _ in 0..MAX_NUM_LINKS {
            let num = self.nums.get(id.as_str()).copied()?;
            let abs_id = short_id(num.kid("abstractNumId")?.attr("val")?)?;
            let mut start = None;
            let mut over = None;
            for o in num.kids().filter(|k| k.is("lvlOverride")) {
                if o.num("ilvl").map(|v| v as u8) == Some(ilvl) {
                    start = o
                        .kid("startOverride")
                        .and_then(|s| s.num("val"))
                        .map(|v| v.clamp(0.0, 1e6) as u32);
                    over = o.kid("lvl");
                }
            }
            let abs = self.abstracts.get(abs_id).copied()?;
            let link = abs
                .kid("numStyleLink")
                .or(abs.kid("styleLink").filter(|_| (0..9).all(|l| self.abs_level(abs, abs_id, l).is_none())))
                .and_then(|l| l.attr("val"));
            if let Some(link) = link {
                let next = self
                    .styles
                    .get(link)?
                    .path("pPr/numPr/numId")?
                    .attr("val")
                    .and_then(short_id)?;
                id = next.to_string();
                continue;
            }
            let lvl = over.or_else(|| self.abs_level(abs, abs_id, ilvl))?;
            return Some((abs_id, lvl, start));
        }
        None
    }

    /// The number format of a level of an abstract numbering.
    fn level_fmt(&self, abs: &str, ilvl: u8) -> Option<String> {
        let a = self.abstracts.get(abs).copied()?;
        let l = self.abs_level(a, abs, ilvl)?;
        l.kid("numFmt")?.attr("val").map(str::to_string)
    }
}

pub(crate) fn roman(mut n: u32) -> String {
    let n0 = n;
    if n == 0 || n > 3999 {
        return n0.to_string();
    }
    let table = [
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    let mut s = String::new();
    for (v, r) in table {
        while n >= v {
            s.push_str(r);
            n -= v;
        }
    }
    s
}

pub(crate) fn letters(n: u32, base: u8) -> String {
    if n == 0 {
        return String::new();
    }
    let ch = (base + ((n - 1) % 26) as u8) as char;
    let times = ((n - 1) / 26 + 1).min(8) as usize;
    std::iter::repeat_n(ch, times).collect()
}

fn format_number(n: u32, fmt: &str) -> String {
    match fmt {
        "lowerLetter" => letters(n, b'a'),
        "upperLetter" => letters(n, b'A'),
        "lowerRoman" => roman(n).to_lowercase(),
        "upperRoman" => roman(n),
        "decimalZero" => format!("{n:02}"),
        "none" => String::new(),
        _ => n.to_string(),
    }
}

/// A bullet character as it should look in a Unicode font (Symbol and Wingdings bullets sit in
/// the private use area or on letters).
pub(crate) fn bullet_char(text: &str, font: Option<&str>) -> String {
    // Case-insensitive, without lowercasing a copy of the name per call.
    let has = |f: &str, n: &str| f.as_bytes().windows(n.len()).any(|w| w.eq_ignore_ascii_case(n.as_bytes()));
    let symbolic = font.is_some_and(|f| has(f, "symbol") || has(f, "wingdings"));
    let c = text.chars().next().unwrap_or('•');
    match c {
        'o' if font.is_some_and(|f| f.contains("Courier")) => "◦".into(),
        '\u{F0A7}' | '§' if symbolic || c == '\u{F0A7}' => "▪".into(),
        '\u{F0FC}' => "✓".into(),
        '\u{F0D8}' => "➢".into(),
        '\u{E000}'..='\u{F8FF}' => "•".into(),
        _ if symbolic => "•".into(),
        _ => text.chars().take(4).collect(),
    }
}

// ---- body ----

/// Field state inside one paragraph: complex fields (`fldChar` begin / instr / separate / end)
/// whose cached result is replaced by the live value (PAGE).
#[derive(Default)]
struct Field {
    depth: usize,
    instr: String,
    in_result: bool,
    page: bool,
}

struct Build<'a, 'd> {
    ctx: &'a Ctx<'d>,
    rels: Vec<Rel>,
    doc: Document,
    style_ids: HashMap<RunStyle, u32>,
    /// Per abstract numbering: the current value of each level (None: not started).
    counters: HashMap<String, [Option<u32>; 9]>,
    /// Image part names in order of first use, and their indexes.
    images: Vec<String>,
    image_ids: HashMap<String, usize>,
    spans: usize,
    text: usize,
    /// A total limit was reached (or cancel was seen): stop reading.
    full: bool,
    cancel: Cancel,
    ticks: u32,
    cancelled: bool,
}

impl<'d> Build<'_, 'd> {
    /// Count one unit of work (a paragraph, a run, a table row); every 64 units, stop if
    /// cancel was set.
    fn tick(&mut self) -> bool {
        self.ticks = self.ticks.wrapping_add(1);
        if self.ticks.is_multiple_of(64) && self.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            self.cancelled = true;
            self.full = true;
        }
        self.full
    }

    fn style_id(&mut self, s: RunStyle) -> u32 {
        if let Some(&i) = self.style_ids.get(&s) {
            return i;
        }
        if self.doc.styles.len() >= MAX_RUN_STYLES {
            return 0;
        }
        let i = self.doc.styles.len() as u32;
        self.doc.styles.push(s.clone());
        self.style_ids.insert(s, i);
        i
    }

    /// The blocks of a container element (body child, cell, header): paragraphs and tables,
    /// looking through content controls and custom XML without recursion.
    fn container(&mut self, root: El<'_>, out: &mut Vec<Block>) {
        self.blocks_in(root, true, 0, out);
    }

    fn blocks_in<'b>(&mut self, root: El<'b>, include_root: bool, depth: usize, out: &mut Vec<Block>) {
        let mut stack: Vec<super::dom::Kids<'b>> = Vec::new();
        if include_root {
            if !self.block(root, depth, out) {
                stack.push(root.kids());
            }
        } else {
            stack.push(root.kids());
        }
        while let Some(it) = stack.last_mut() {
            if self.full {
                return;
            }
            let Some(e) = it.next() else {
                stack.pop();
                continue;
            };
            if !self.block(e, depth, out) && stack.len() < MAX_CONTAINER_DEPTH {
                stack.push(e.kids());
            }
        }
    }

    /// Handle `e` if it is a block; false for a container whose children should be visited.
    fn block(&mut self, e: El<'_>, depth: usize, out: &mut Vec<Block>) -> bool {
        match e.name() {
            "p" => {
                self.paragraph(e, out);
                true
            }
            "tbl" => {
                if depth >= MAX_TABLE_DEPTH {
                    // Too deep: its paragraphs, in order, as plain blocks.
                    for d in e.descendants() {
                        if d.is("p") && !self.full {
                            self.paragraph(d, out);
                        }
                    }
                } else {
                    let t = self.table(e, depth + 1);
                    out.push(Block::Table(t));
                }
                true
            }
            "sdt" | "sdtContent" | "customXml" | "body" | "hdr" | "ftr" | "smartTag" => false,
            _ => true,
        }
    }

    fn table(&mut self, t: El<'_>, depth: usize) -> Table {
        let columns: Vec<f64> = t
            .kid("tblGrid")
            .map(|g| {
                g.kids()
                    .filter(|c| c.is("gridCol"))
                    .take(MAX_COLS)
                    .map(|c| twips(c.num("w").unwrap_or(0.0)).clamp(0.0, MAX_PAGE))
                    .collect()
            })
            .unwrap_or_default();
        let tbl_pr = t.kid("tblPr");
        let has_borders = |b: Option<El>| {
            b.is_some_and(|b| {
                b.kids()
                    .any(|e| !matches!(e.attr("val"), Some("nil" | "none") | None))
            })
        };
        let style = tbl_pr
            .and_then(|p| p.kid("tblStyle"))
            .and_then(|s| s.attr("val"));
        let mut borders = has_borders(tbl_pr.and_then(|p| p.kid("tblBorders")));
        if let Some(id) = style.and_then(short_id) {
            borders |= self.ctx.style_borders(id, has_borders);
        }
        let indent = tbl_pr
            .and_then(|p| p.kid("tblInd"))
            .and_then(|i| i.num("w"))
            .map(|v| twips(v).clamp(-MAX_PAGE, MAX_PAGE))
            .unwrap_or(0.0);
        let mut rows: Vec<Vec<Cell>> = Vec::new();
        // Vertical merges: (grid column) → (row, cell index) of the cell that started it.
        for tr in t.kids().filter(|k| k.is("tr")) {
            if rows.len() >= MAX_ROWS || self.tick() {
                self.doc.truncated = true;
                break;
            }
            let mut row = Vec::new();
            let mut col = 0usize;
            for tc in tr.kids().filter(|k| k.is("tc")) {
                if col >= MAX_COLS {
                    break;
                }
                let pr = tc.kid("tcPr");
                let span = pr
                    .and_then(|p| p.kid("gridSpan"))
                    .and_then(|s| s.num("val"))
                    .map(|v| v.clamp(1.0, MAX_COLS as f64) as usize)
                    .unwrap_or(1)
                    .min(MAX_COLS - col);
                let vmerge = pr.and_then(|p| p.kid("vMerge"));
                let merged = vmerge.is_some_and(|v| v.attr("val") != Some("restart"));
                let shading = pr.and_then(|p| p.kid("shd")).and_then(|s| hex(s.attr("fill")));
                let mut blocks = Vec::new();
                if !merged {
                    self.blocks_in(tc, false, depth, &mut blocks);
                }
                row.push(Cell {
                    column: col,
                    col_span: span,
                    row_span: 1,
                    merged,
                    shading,
                    blocks,
                });
                col += span;
            }
            // Extend the cells these merged cells continue.
            for c in row.iter().filter(|c| c.merged) {
                for prev in rows.iter_mut().rev() {
                    if let Some(p) = prev.iter_mut().find(|p| p.column == c.column) {
                        if !p.merged {
                            p.row_span = p.row_span.saturating_add(1);
                            break;
                        }
                    } else {
                        break;
                    }
                }
            }
            rows.push(row);
        }
        let mut columns = columns;
        let used = rows
            .iter()
            .map(|r| r.iter().map(|c| c.column + c.col_span).max().unwrap_or(0))
            .max()
            .unwrap_or(0);
        if columns.len() < used {
            columns.resize(used, 0.0);
        }
        Table {
            columns,
            rows,
            borders,
            indent,
        }
    }

    fn paragraph(&mut self, p: El<'_>, out: &mut Vec<Block>) {
        if self.tick() {
            return;
        }
        let ctx = self.ctx;
        let ppr = p.kid("pPr");
        let style = ctx.para_style(ppr);
        let resolved = ctx.para_base(style);
        let mut pp = resolved.0.clone();
        // The level's indents sit between the style's and the paragraph's own.
        let mut num = pp.num.clone();
        let mut direct = PProps::default();
        direct.apply(ppr);
        if direct.num.is_some() {
            num = direct.num.clone();
        } else if let (Some((_, l)), Some(dl)) = (num.as_mut(), ppr.and_then(|p| p.path("numPr/ilvl")).and_then(|i| i.num("val"))) {
            *l = dl.clamp(0.0, 8.0) as u8;
        }
        let base = resolved.1.clone();
        let mut marker = None;
        if let Some((id, ilvl)) = num.filter(|(id, _)| id != "0")
            && let Some(level) = ctx.level(&id, ilvl)
        {
            pp.merge(&level.ppr);
            marker = self.marker(&level, ilvl, &base);
        }
        pp.apply(ppr);
        let style_p = pp.resolve();
        let mut mark_props = base.clone();
        mark_props.apply(ppr.and_then(|p| p.kid("rPr")), &ctx.fonts);
        let mark = self.style_id(mark_props.resolve());
        let spans = self.runs(p, &base);
        out.push(Block::Para(Paragraph {
            style: style_p,
            marker,
            mark,
            spans,
            break_after: pp.sect
                && ppr
                    .and_then(|p| p.path("sectPr/type"))
                    .and_then(|t| t.attr("val"))
                    != Some("continuous"),
        }));
    }

    fn marker(&mut self, lvl: &Level, ilvl: u8, base: &RProps) -> Option<(String, u32)> {
        let i = ilvl as usize;
        let c = self.counters.entry(lvl.abs.clone()).or_insert([None; 9]);
        let slot = c.get_mut(i)?;
        *slot = Some(match *slot {
            Some(v) => v.saturating_add(1),
            None => lvl.start,
        });
        for deeper in c.iter_mut().skip(i + 1) {
            *deeper = None;
        }
        let counts = *c;
        let fmt = lvl.fmt.as_str();
        let s = if fmt == "bullet" {
            bullet_char(&lvl.text, lvl.font.as_deref())
        } else {
            // "%1.%2." → each level's count in its own format (siblings in the same list).
            let mut s = String::new();
            let mut chars = lvl.text.chars().peekable();
            while let Some(ch) = chars.next() {
                if ch == '%'
                    && let Some(d) = chars.peek().and_then(|d| d.to_digit(10))
                    && (1..=9).contains(&d)
                {
                    chars.next();
                    let k = (d - 1) as usize;
                    let n = counts.get(k).copied().flatten().unwrap_or(1);
                    let f = if k == i {
                        fmt.to_string()
                    } else {
                        self.ctx
                            .level_fmt(&lvl.abs, k as u8)
                            .unwrap_or_else(|| "decimal".into())
                    };
                    s.push_str(&format_number(n, &f));
                } else {
                    s.push(ch);
                }
                if s.len() > 64 {
                    break;
                }
            }
            s
        };
        if s.is_empty() {
            return None;
        }
        let mut props = base.clone();
        props.merge(&lvl.rpr);
        if fmt == "bullet" {
            props.font = base.font.clone();
        }
        props.underline = Some(false);
        let id = self.style_id(props.resolve());
        Some((s, id))
    }

    /// The spans of a paragraph's runs (through hyperlinks, insertions, content controls and
    /// simple fields; not deleted text or text boxes).
    fn runs(&mut self, p: El<'_>, base: &RProps) -> Vec<Span> {
        let mut spans: Vec<Span> = Vec::new();
        let mut field = Field::default();
        let mut i = p.index() + 1;
        let end = p.end();
        while i < end {
            let e = p.at(i);
            match e.name() {
                "pPr" | "txbxContent" | "del" | "moveFrom" | "p" | "tbl" | "rPr" | "fldData"
                | "AlternateContent" => {
                    i = e.end();
                    continue;
                }
                "fldSimple" => {
                    if is_page(e.attr("instr").unwrap_or("")) {
                        let id = self.run_style(base, None);
                        self.push(&mut spans, id, Inline::PageNumber);
                        i = e.end();
                        continue;
                    }
                }
                "r" => {
                    self.run(e, base, &mut spans, &mut field);
                    i = e.end();
                    continue;
                }
                _ => {}
            }
            i += 1;
        }
        spans
    }

    fn run_style(&mut self, base: &RProps, rpr: Option<El<'_>>) -> u32 {
        let props = self.run_props(base, rpr);
        self.style_id(props.resolve())
    }

    fn run_props(&self, base: &RProps, rpr: Option<El<'_>>) -> RProps {
        let mut props = base.clone();
        if let Some(rs) = rpr.and_then(|r| r.kid("rStyle")).and_then(|s| s.attr("val")).and_then(short_id) {
            props.merge(&self.ctx.char_style(rs));
        }
        props.apply(rpr, &self.ctx.fonts);
        props
    }

    fn run(&mut self, r: El<'_>, base: &RProps, spans: &mut Vec<Span>, field: &mut Field) {
        if self.tick() {
            return;
        }
        let rpr = r.kid("rPr");
        let props = self.run_props(base, rpr);
        let hidden = props.vanish == Some(true);
        let caps = props.caps == Some(true);
        let id = self.style_id(props.resolve());
        for k in r.kids() {
            if self.full {
                return;
            }
            match k.name() {
                "fldChar" => match k.attr("fldCharType") {
                    Some("begin") => {
                        field.depth += 1;
                        if field.depth == 1 {
                            field.instr.clear();
                            field.in_result = false;
                            field.page = false;
                        }
                    }
                    Some("separate") if field.depth == 1 => {
                        field.in_result = true;
                        if is_page(&field.instr) {
                            field.page = true;
                            self.push(spans, id, Inline::PageNumber);
                        }
                    }
                    Some("end") => {
                        if field.depth == 1 && !field.in_result && is_page(&field.instr) {
                            self.push(spans, id, Inline::PageNumber);
                        }
                        field.depth = field.depth.saturating_sub(1);
                        if field.depth == 0 {
                            field.in_result = false;
                            field.page = false;
                        }
                    }
                    _ => {}
                },
                "instrText" if field.depth == 1 && !field.in_result => {
                    if field.instr.len() < 256 {
                        field.instr.push_str(k.text());
                    }
                }
                _ if field.depth > 0 && (!field.in_result || field.page) => {}
                _ if hidden => {}
                "t" => {
                    let t = k.text();
                    if caps {
                        self.text_span(spans, id, &t.to_uppercase());
                    } else {
                        self.text_span(spans, id, t);
                    }
                }
                "tab" | "ptab" => self.push(spans, id, Inline::Tab),
                "br" => {
                    let inline = match k.attr("type") {
                        Some("page") => Inline::PageBreak,
                        _ => Inline::LineBreak,
                    };
                    self.push(spans, id, inline);
                }
                "cr" => self.push(spans, id, Inline::LineBreak),
                "noBreakHyphen" => self.text_span(spans, id, "\u{2011}"),
                "sym" => {
                    let c = k
                        .attr("char")
                        .and_then(|c| u32::from_str_radix(c, 16).ok())
                        .and_then(char::from_u32);
                    if let Some(c) = c {
                        let s = bullet_char(&c.to_string(), k.attr("font"));
                        self.text_span(spans, id, &s);
                    }
                }
                "drawing" => {
                    let ext = k.find("extent");
                    let size = ext.map(|e| {
                        (
                            e.num("cx").unwrap_or(0.0) / EMU_PER_PT,
                            e.num("cy").unwrap_or(0.0) / EMU_PER_PT,
                        )
                    });
                    if let Some(blip) = k.find("blip")
                        && let Some(rid) = blip.rid("embed")
                    {
                        self.image(spans, id, rid, size);
                    }
                }
                "pict" | "object" => {
                    if let Some(img) = k.find("imagedata")
                        && let Some(rid) = img.rid("id")
                    {
                        let size = k
                            .find("shape")
                            .and_then(|s| s.attr("style"))
                            .and_then(vml_size);
                        self.image(spans, id, rid, size);
                    }
                }
                _ => {}
            }
        }
    }

    fn image(&mut self, spans: &mut Vec<Span>, style: u32, rid: &str, size: Option<(f64, f64)>) {
        let Some(target) = rel_by_id(&self.rels, rid).map(|r| r.target.clone()) else {
            return;
        };
        let image = match self.image_ids.get(&target) {
            Some(&i) => i,
            None => {
                if self.images.len() >= MAX_IMAGES {
                    self.doc.truncated = true;
                    return;
                }
                let i = self.images.len();
                self.image_ids.insert(target.clone(), i);
                self.images.push(target);
                i
            }
        };
        let (w, h) = size.unwrap_or((0.0, 0.0));
        let clamp = |v: f64| if v.is_finite() { v.clamp(0.0, MAX_PAGE) } else { 0.0 };
        self.push(
            spans,
            style,
            Inline::Image {
                image,
                width: clamp(w),
                height: clamp(h),
            },
        );
    }

    fn text_span(&mut self, spans: &mut Vec<Span>, style: u32, t: &str) {
        if t.is_empty() {
            return;
        }
        if self.text.saturating_add(t.len()) > MAX_TEXT {
            self.full = true;
            self.doc.truncated = true;
            return;
        }
        self.text += t.len();
        if let Some(Span {
            style: s,
            inline: Inline::Text(prev),
        }) = spans.last_mut()
            && *s == style
        {
            prev.push_str(t);
            return;
        }
        self.push(spans, style, Inline::Text(t.to_string()));
    }

    fn push(&mut self, spans: &mut Vec<Span>, style: u32, inline: Inline) {
        if self.spans >= MAX_SPANS {
            self.full = true;
            self.doc.truncated = true;
            return;
        }
        self.spans += 1;
        spans.push(Span { style, inline });
    }
}

/// Whether a field instruction is PAGE (the page number), not NUMPAGES or PAGEREF.
fn is_page(instr: &str) -> bool {
    instr.split_whitespace().next().is_some_and(|w| w.eq_ignore_ascii_case("PAGE"))
}

/// `width:120pt;height:3in` (VML shape style) in points.
fn vml_size(style: &str) -> Option<(f64, f64)> {
    let mut w = None;
    let mut h = None;
    for part in style.split(';') {
        let Some((k, v)) = part.split_once(':') else { continue };
        let v = v.trim();
        let at = v.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(v.len());
        let (num, unit) = (v.get(..at).unwrap_or(""), v.get(at..).unwrap_or(""));
        let Ok(n) = num.trim().parse::<f64>() else { continue };
        let pt = match unit {
            "in" => n * 72.0,
            "cm" => n * 72.0 / 2.54,
            "mm" => n * 72.0 / 25.4,
            "px" => n * 0.75,
            _ => n,
        };
        match k.trim() {
            "width" => w = Some(pt),
            "height" => h = Some(pt),
            _ => {}
        }
    }
    Some((w?, h?))
}
