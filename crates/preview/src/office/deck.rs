//! PowerPoint decks (.pptx) as a model for the paged view: one display list per slide, with
//! layout and master placeholders inherited, theme colours and fonts resolved, text styled level
//! by level (presentation defaults, master text styles, master, layout and shape list styles,
//! paragraph and run properties), bullets numbered, group transforms composed, preset and custom
//! geometry turned into paths and tables turned into cells. `preview_ui` draws it with
//! CoreGraphics, one PDF page per slide.
//!
//! A deck is read slide by slide (`Deck::slide`), so the first slide can be shown before the
//! rest are read; layouts, masters and themes are parsed once. Everything is bounded: the package
//! budget, the elements of each part, the parts cached, items and text per slide, group nesting
//! (an explicit stack, never recursion), path commands, and image bytes.

use super::doc::{Align, letters, roman};
use super::dom::{Dom, El, Kids};
use super::{
    Budget, Rd, Rel, Zip, face, numbered_parts, rel_by_id, short_id, open_package, part_rels, read_part, read_part_capped,
    theme_fonts,
};
use crate::{Cancel, Error};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::rc::Rc;

/// sRGB red, green, blue and alpha, 0–1.
pub type Rgba = [f64; 4];
/// Affine transform (a, b, c, d, tx, ty): x' = a·x + c·y + tx, y' = b·x + d·y + ty.
pub type Transform = [f64; 6];

pub const IDENTITY: Transform = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

const EMU_PER_PT: f64 = 12_700.0;
/// Largest slide side, in points (PDF's own limit is 14,400).
const MAX_SLIDE: f64 = 14_400.0;
/// Coordinates beyond this (points) are clamped.
const MAX_COORD: f64 = 1.0e6;
const MAX_PART_NODES: usize = 500_000;
/// Elements kept in the layout/master/theme cache, all parts together.
const MAX_CACHED_NODES: usize = 2_000_000;
const MAX_ITEMS: usize = 5_000;
const MAX_SLIDE_TEXT: usize = 1 << 20;
const MAX_GROUP_DEPTH: usize = 32;
const MAX_PATH_CMDS: usize = 20_000;
const MAX_IMAGE_PART: u64 = 32 << 20;
/// Image bytes delivered with one slide.
const MAX_SLIDE_IMAGE_BYTES: u64 = 128 << 20;
const MAX_TABLE_CELLS: usize = 4_000;

#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub budget: Budget,
    /// Largest part read (the pane keeps its transient memory small).
    pub part_cap: u64,
}

impl Options {
    pub const VIEWER: Options = Options {
        budget: Budget::PAGES,
        part_cap: 64 << 20,
    };
    pub const PANE: Options = Options {
        budget: Budget::DEFAULT,
        part_cap: 16 << 20,
    };
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// One segment of a path, in 0–1 coordinates of the shape's box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PathCmd {
    Move(f64, f64),
    Line(f64, f64),
    Quad(f64, f64, f64, f64),
    Cubic(f64, f64, f64, f64, f64, f64),
    Close,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Geom {
    Rect,
    /// Corner radius as a fraction of the shorter side.
    RoundRect(f64),
    Ellipse,
    /// From the top-left to the bottom-right corner (flips choose the diagonal).
    Line,
    Path(Vec<PathCmd>),
    /// A geometry this reader does not draw (its text still is).
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Anchor {
    Top,
    Middle,
    Bottom,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Bullet {
    pub text: String,
    pub color: Option<Rgba>,
    /// Size relative to the first run's.
    pub scale: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextRun {
    /// Line breaks are U+2028.
    pub text: String,
    /// Shared between runs; at most 128 bytes.
    pub font: Arc<str>,
    pub size: f64,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub color: Rgba,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextPara {
    pub align: Align,
    pub margin_left: f64,
    /// First line relative to `margin_left` (negative: hanging).
    pub indent: f64,
    pub before: f64,
    pub after: f64,
    /// Multiple of single spacing, or exact points.
    pub line_multiple: Option<f64>,
    pub line_exact: Option<f64>,
    pub bullet: Option<Bullet>,
    pub runs: Vec<TextRun>,
    /// Size of an empty paragraph's line.
    pub end_size: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextBox {
    /// Left, top, right, bottom insets.
    pub insets: [f64; 4],
    pub anchor: Anchor,
    pub wrap: bool,
    pub paras: Vec<TextPara>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Shape {
    pub rect: Rect,
    /// Degrees clockwise, about the centre.
    pub rotation: f64,
    pub flip_h: bool,
    pub flip_v: bool,
    pub geom: Geom,
    pub fill: Option<Rgba>,
    /// Colour and width in points.
    pub line: Option<(Rgba, f64)>,
    pub text: Option<TextBox>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Picture {
    pub rect: Rect,
    pub rotation: f64,
    pub flip_h: bool,
    pub flip_v: bool,
    /// Index into the deck's images (bytes arrive with the first slide that uses it).
    pub image: usize,
    /// Fractions cropped off the left, top, right and bottom.
    pub crop: [f64; 4],
}

#[derive(Debug, Clone, PartialEq)]
pub enum ItemKind {
    Shape(Shape),
    Picture(Picture),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    /// Group transforms from the item's coordinates to the slide's.
    pub transform: Transform,
    pub kind: ItemKind,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Slide {
    pub background: Option<Rgba>,
    pub background_image: Option<usize>,
    pub items: Vec<Item>,
    /// Bytes of images this slide is the first to use: (image index, bytes).
    pub images: Vec<(usize, Vec<u8>)>,
    /// Some of the slide was left out (a limit was reached).
    pub truncated: bool,
}

struct Part {
    dom: Dom,
    rels: Vec<Rel>,
    /// Its placeholders (direct children of the shape tree), indexed once.
    ph: PhIndex,
}

/// Node indexes of a part's placeholders: the first by idx, by type, and by normalised type.
#[derive(Default)]
struct PhIndex {
    by_idx: HashMap<String, u32>,
    by_type: HashMap<String, u32>,
    by_norm: HashMap<String, u32>,
}

impl PhIndex {
    fn new(dom: &Dom, rd: &Rd) -> Result<PhIndex, Error> {
        let mut x = PhIndex::default();
        let Some(tree) = dom.root().and_then(|r| r.path("cSld/spTree")) else {
            return Ok(x);
        };
        for (n, k) in tree.kids().enumerate() {
            if n % 1024 == 1023 {
                rd.check()?;
            }
            let Some((t, idx)) = ph_of(k) else { continue };
            if let Some(i) = idx {
                x.by_idx.entry(i).or_insert(k.index());
            }
            x.by_norm.entry(norm_type(&t).to_string()).or_insert(k.index());
            x.by_type.entry(t).or_insert(k.index());
        }
        Ok(x)
    }
}

impl Part {
    fn rel(&self, id: &str) -> Option<&Rel> {
        rel_by_id(&self.rels, id)
    }
    fn rel_of(&self, kind: &str) -> Option<String> {
        self.rels
            .iter()
            .find(|r| r.kind == kind && !r.external)
            .map(|r| r.target.clone())
    }
    fn root(&self) -> Option<El<'_>> {
        self.dom.root()
    }
}

#[derive(Debug, Default)]
struct Theme {
    colors: Vec<(String, [f64; 3])>,
    major: Arc<str>,
    minor: Arc<str>,
    /// Line widths of the format scheme (lnRef idx 1, 2, 3), points.
    lines: Vec<f64>,
}

/// An open deck, read one slide at a time.
pub struct Deck {
    zip: Zip,
    rd: Rd,
    pub width: f64,
    pub height: f64,
    /// Slides were left out (relationships past the cap or over-long).
    pub truncated: bool,
    slides: Vec<String>,
    pres: Option<Dom>,
    /// Layouts and masters (a deck has a few dozen at most).
    cache: HashMap<String, Rc<Part>>,
    themes: HashMap<String, Rc<Theme>>,
    cached_nodes: usize,
    image_ids: HashMap<String, usize>,
}

impl Deck {
    pub fn open(path: &Path, opts: &Options, cancel: &Cancel) -> Result<Deck, Error> {
        let mut rd = Rd::new(opts.budget, cancel);
        rd.part_cap = opts.part_cap;
        let mut zip = open_package(path, &rd)?;
        let pres_name = "ppt/presentation.xml";
        if zip.by_name(pres_name).is_err() {
            return Err(Error::Unsupported);
        }
        let xml = read_part(&mut zip, &mut rd, pres_name)?;
        let pres = Dom::parse(&xml, &mut rd, MAX_PART_NODES)?;
        drop(xml);
        let rels = part_rels(&mut zip, &mut rd, pres_name)?;
        let (mut width, mut height) = (720.0, 540.0);
        let mut slides = Vec::new();
        if let Some(root) = pres.root() {
            if let Some(sz) = root.kid("sldSz") {
                width = emu(sz.attr("cx")).unwrap_or(width);
                height = emu(sz.attr("cy")).unwrap_or(height);
            }
            if let Some(list) = root.kid("sldIdLst") {
                for (n, id) in list.kids().filter(|k| k.is("sldId")).enumerate() {
                    if n % 1024 == 1023 {
                        rd.check()?;
                    }
                    if let Some(r) = id.rid("id").and_then(|rid| rel_by_id(&rels, rid)) {
                        slides.push(r.target.clone());
                    }
                }
            }
        }
        slides.retain(|s| zip.by_name(s).is_ok());
        if slides.is_empty() {
            slides = numbered_parts(&zip, "ppt/slides/slide");
        }
        let side = |v: f64, d: f64| {
            if v.is_finite() && v >= 1.0 {
                v.clamp(36.0, MAX_SLIDE)
            } else {
                d
            }
        };
        let truncated = rd.truncated;
        Ok(Deck {
            zip,
            rd,
            width: side(width, 720.0),
            height: side(height, 540.0),
            truncated,
            slides,
            pres: Some(pres),
            cache: HashMap::new(),
            themes: HashMap::new(),
            cached_nodes: 0,
            image_ids: HashMap::new(),
        })
    }

    pub fn slide_count(&self) -> usize {
        self.slides.len()
    }

    fn part(&mut self, name: &str, cache: bool) -> Result<Rc<Part>, Error> {
        if let Some(p) = self.cache.get(name) {
            return Ok(p.clone());
        }
        let xml = read_part(&mut self.zip, &mut self.rd, name)?;
        let dom = Dom::parse(&xml, &mut self.rd, MAX_PART_NODES)?;
        drop(xml);
        let rels = part_rels(&mut self.zip, &mut self.rd, name)?;
        let ph = PhIndex::new(&dom, &self.rd)?;
        let p = Rc::new(Part { dom, rels, ph });
        if cache && self.cached_nodes.saturating_add(p.dom.len()) <= MAX_CACHED_NODES {
            self.cached_nodes += p.dom.len();
            self.cache.insert(name.to_string(), p.clone());
        }
        Ok(p)
    }

    fn theme(&mut self, name: Option<String>) -> Result<Rc<Theme>, Error> {
        let Some(name) = name else {
            return Ok(Rc::new(Theme::default()));
        };
        if let Some(t) = self.themes.get(&name) {
            return Ok(t.clone());
        }
        let t = match self.part(&name, false) {
            Ok(p) => Rc::new(read_theme(&p)),
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(Error::TooLarge) => return Err(Error::TooLarge),
            Err(_) => Rc::new(Theme::default()),
        };
        self.themes.insert(name, t.clone());
        Ok(t)
    }

    /// Slide `index` (0-based) as a display list.
    pub fn slide(&mut self, index: usize) -> Result<Slide, Error> {
        self.rd.check()?;
        let name = self.slides.get(index).cloned().ok_or(Error::Unsupported)?;
        let slide = self.part(&name, false)?;
        let layout = match slide.rel_of("slideLayout") {
            Some(n) if self.zip.by_name(&n).is_ok() => Some(self.part(&n, true)?),
            _ => None,
        };
        let master = match layout.as_ref().and_then(|l| l.rel_of("slideMaster")) {
            Some(n) if self.zip.by_name(&n).is_ok() => Some(self.part(&n, true)?),
            _ => None,
        };
        let theme = self.theme(master.as_ref().and_then(|m| m.rel_of("theme")))?;
        let pres = self.pres.take();
        let mut out = Out {
            items: Vec::new(),
            images: Vec::new(),
            ids: &mut self.image_ids,
            text: 0,
            truncated: false,
            cancel: self.rd.cancel.clone(),
            ticks: 0,
            cancelled: false,
        };
        let bg_image;
        let background;
        {
            let sc = Sc::new(
                &slide,
                layout.as_deref(),
                master.as_deref(),
                &theme,
                pres.as_ref().and_then(Dom::root),
                index + 1,
            );
            (background, bg_image) = sc.background(&mut out);
            let shows = |p: Option<&Part>| {
                p.and_then(Part::root)
                    .and_then(|r| r.attr("showMasterSp"))
                    .is_none_or(|v| v != "0" && v != "false")
            };
            let (slide_shows, layout_shows) = (shows(Some(&slide)), shows(layout.as_deref()));
            if let Some(m) = master.as_deref()
                && slide_shows
                && layout_shows
            {
                sc.tree(m, true, &mut out);
            }
            if let Some(l) = layout.as_deref()
                && slide_shows
            {
                sc.tree(l, true, &mut out);
            }
            sc.tree(&slide, false, &mut out);
        }
        self.pres = pres;
        if out.cancelled {
            return Err(Error::Cancelled);
        }
        let Out {
            items,
            images,
            truncated,
            ..
        } = out;
        let mut s = Slide {
            background,
            background_image: bg_image,
            items,
            images: Vec::new(),
            truncated,
        };
        let mut left = MAX_SLIDE_IMAGE_BYTES;
        for (i, part) in images {
            self.rd.check()?;
            let size = self.zip.by_name(&part).map(|f| f.size()).ok();
            let cap = MAX_IMAGE_PART.min(left);
            if let Some(sz) = size
                && sz <= cap
            {
                match read_part_capped(&mut self.zip, &mut self.rd, &part, cap) {
                    Ok(d) => {
                        left -= d.len() as u64;
                        s.images.push((i, d));
                    }
                    Err(Error::Cancelled) => return Err(Error::Cancelled),
                    Err(_) => s.truncated = true,
                }
            } else {
                s.truncated = true;
            }
        }
        s.truncated |= self.rd.truncated;
        Ok(s)
    }
}

fn read_theme(p: &Part) -> Theme {
    let mut t = Theme::default();
    let Some(root) = p.root() else { return t };
    let (major, minor) = theme_fonts(root);
    (t.major, t.minor) = (Arc::from(major), Arc::from(minor));
    if let Some(scheme) = root.path("themeElements/clrScheme") {
        for c in scheme.kids() {
            let v = c
                .kid("srgbClr")
                .and_then(|s| s.attr("val"))
                .or_else(|| c.kid("sysClr").and_then(|s| s.attr("lastClr")))
                .and_then(hex);
            if let Some(v) = v
                && c.name().len() <= 32
            {
                t.colors.push((c.name().to_string(), v));
            }
        }
    }
    if let Some(lst) = root.path("themeElements/fmtScheme/lnStyleLst") {
        t.lines = lst
            .kids()
            .filter(|l| l.is("ln"))
            .map(|l| l.num("w").map(|w| w / EMU_PER_PT).unwrap_or(0.75).clamp(0.0, 100.0))
            .collect();
    }
    t
}

fn hex(v: &str) -> Option<[f64; 3]> {
    if v.len() != 6 {
        return None;
    }
    let n = u32::from_str_radix(v, 16).ok()?;
    Some([
        f64::from((n >> 16) as u8) / 255.0,
        f64::from((n >> 8) as u8) / 255.0,
        f64::from(n as u8) / 255.0,
    ])
}

/// EMU to points, clamped; None when absent or not a number.
fn emu(v: Option<&str>) -> Option<f64> {
    let v = v?.trim().parse::<f64>().ok().filter(|v| v.is_finite())?;
    Some((v / EMU_PER_PT).clamp(-MAX_COORD, MAX_COORD))
}

fn pct(v: Option<&str>) -> Option<f64> {
    v?.trim()
        .trim_end_matches('%')
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
}

fn rgb_to_hsl([r, g, b]: [f64; 3]) -> [f64; 3] {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    if max == min {
        return [0.0, 0.0, l];
    }
    let d = max - min;
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let h = if max == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    [h / 6.0, s, l]
}

fn hsl_to_rgb([h, s, l]: [f64; 3]) -> [f64; 3] {
    if s == 0.0 {
        return [l, l, l];
    }
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    let f = |mut t: f64| {
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    [f(h + 1.0 / 3.0), f(h), f(h - 1.0 / 3.0)]
}

fn named(n: &str) -> Option<[f64; 3]> {
    Some(match n {
        "black" => [0.0, 0.0, 0.0],
        "white" => [1.0, 1.0, 1.0],
        "red" => [1.0, 0.0, 0.0],
        "green" => [0.0, 0.5, 0.0],
        "blue" => [0.0, 0.0, 1.0],
        "yellow" => [1.0, 1.0, 0.0],
        "gray" | "grey" => [0.5, 0.5, 0.5],
        "darkGray" | "dkGray" => [0.66, 0.66, 0.66],
        "lightGray" | "ltGray" => [0.83, 0.83, 0.83],
        "orange" => [1.0, 0.65, 0.0],
        _ => return None,
    })
}

fn compose(p: Transform, q: Transform) -> Transform {
    [
        p[0] * q[0] + p[2] * q[1],
        p[1] * q[0] + p[3] * q[1],
        p[0] * q[2] + p[2] * q[3],
        p[1] * q[2] + p[3] * q[3],
        p[0] * q[4] + p[2] * q[5] + p[4],
        p[1] * q[4] + p[3] * q[5] + p[5],
    ]
}

/// Where a slide's items, image references and text totals collect.
struct Out<'i> {
    items: Vec<Item>,
    /// (image index, part name) of images first used by this slide.
    images: Vec<(usize, String)>,
    ids: &'i mut HashMap<String, usize>,
    text: usize,
    truncated: bool,
    cancel: Cancel,
    ticks: u32,
    /// Cancel was seen: stop walking (the caller returns `Cancelled`).
    cancelled: bool,
}

impl Out<'_> {
    /// Count one unit of work (a shape, a paragraph); true once the walk should stop because
    /// cancel was set (checked every 64 units).
    fn tick(&mut self) -> bool {
        self.ticks = self.ticks.wrapping_add(1);
        if self.ticks.is_multiple_of(64) && self.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            self.cancelled = true;
        }
        self.cancelled
    }

    fn push(&mut self, item: Item) {
        if self.items.len() >= MAX_ITEMS {
            self.truncated = true;
        } else {
            self.items.push(item);
        }
    }

    fn image(&mut self, part: &Part, rid: Option<&str>) -> Option<usize> {
        let target = part.rel(rid?)?.target.clone();
        if let Some(&i) = self.ids.get(&target) {
            return Some(i);
        }
        let i = self.ids.len();
        self.ids.insert(target.clone(), i);
        self.images.push((i, target));
        Some(i)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TextKind {
    Title,
    Body,
    Other,
    Table,
}

/// Placeholder (type, idx); a missing type is "body" and object placeholders count as body.
fn ph_of(e: El) -> Option<(String, Option<String>)> {
    let nv = e.kids().find(|k| k.name().starts_with("nv"))?;
    let ph = nv.path("nvPr/ph")?;
    let t = match ph.attr("type").and_then(short_id).unwrap_or("body") {
        "obj" => "body",
        t => t,
    };
    Some((t.to_string(), ph.attr("idx").and_then(short_id).map(str::to_string)))
}

fn norm_type(t: &str) -> &str {
    match t {
        "ctrTitle" => "title",
        "subTitle" | "obj" => "body",
        t => t,
    }
}

/// Slide context: the slide, its layout and master, theme and presentation defaults.
struct Sc<'a> {
    slide: &'a Part,
    layout: Option<&'a Part>,
    master: Option<&'a Part>,
    theme: &'a Theme,
    defaults: Option<El<'a>>,
    clr_map: Vec<(&'a str, &'a str)>,
    number: usize,
}

impl<'a> Sc<'a> {
    fn new(
        slide: &'a Part,
        layout: Option<&'a Part>,
        master: Option<&'a Part>,
        theme: &'a Theme,
        pres: Option<El<'a>>,
        number: usize,
    ) -> Self {
        let mut clr_map = Vec::new();
        if let Some(m) = master.and_then(Part::root).and_then(|r| r.kid("clrMap")) {
            for k in "bg1 tx1 bg2 tx2 accent1 accent2 accent3 accent4 accent5 accent6 hlink folHlink"
                .split(' ')
            {
                if let Some(v) = m.attr(k) {
                    clr_map.push((k, v));
                }
            }
        }
        Sc {
            slide,
            layout,
            master,
            theme,
            defaults: pres.and_then(|p| p.kid("defaultTextStyle")),
            clr_map,
            number,
        }
    }

    fn scheme(&self, name: &str) -> Option<[f64; 3]> {
        let mapped = match self.clr_map.iter().find(|(k, _)| *k == name) {
            Some((_, v)) => *v,
            None => match name {
                "bg1" => "lt1",
                "tx1" => "dk1",
                "bg2" => "lt2",
                "tx2" => "dk2",
                n => n,
            },
        };
        self.theme
            .colors
            .iter()
            .find(|(k, _)| k == mapped)
            .map(|(_, c)| *c)
    }

    /// The colour chosen inside `holder` (a fill, a style reference, a bullet colour), with
    /// its modifiers applied; `ph` stands in for `phClr`.
    fn color(&self, holder: Option<El>, ph: Option<Rgba>) -> Option<Rgba> {
        for k in holder?.kids() {
            let base: Option<Rgba> = match k.name() {
                "srgbClr" => k.attr("val").and_then(hex).map(|c| [c[0], c[1], c[2], 1.0]),
                "schemeClr" => match k.attr("val") {
                    Some("phClr") => ph,
                    Some(v) => self.scheme(v).map(|c| [c[0], c[1], c[2], 1.0]),
                    None => None,
                },
                "sysClr" => k
                    .attr("lastClr")
                    .and_then(hex)
                    .or(match k.attr("val") {
                        Some("window") => Some([1.0; 3]),
                        Some(_) => Some([0.0; 3]),
                        None => None,
                    })
                    .map(|c| [c[0], c[1], c[2], 1.0]),
                "prstClr" => k.attr("val").and_then(named).map(|c| [c[0], c[1], c[2], 1.0]),
                "scrgbClr" => {
                    let c = |n| pct(k.attr(n)).map(|v| (v / 100_000.0).clamp(0.0, 1.0));
                    Some([c("r")?, c("g")?, c("b")?, 1.0])
                }
                "hslClr" => {
                    let h = pct(k.attr("hue")).unwrap_or(0.0) / 21_600_000.0;
                    let s = pct(k.attr("sat")).unwrap_or(0.0) / 100_000.0;
                    let l = pct(k.attr("lum")).unwrap_or(0.0) / 100_000.0;
                    let c = hsl_to_rgb([h.rem_euclid(1.0), s.clamp(0.0, 1.0), l.clamp(0.0, 1.0)]);
                    Some([c[0], c[1], c[2], 1.0])
                }
                _ => continue,
            };
            let mut c = base?;
            for m in k.kids() {
                let v = pct(m.attr("val")).unwrap_or(100_000.0) / 100_000.0;
                match m.name() {
                    "lumMod" | "lumOff" | "satMod" => {
                        let mut hsl = rgb_to_hsl([c[0], c[1], c[2]]);
                        match m.name() {
                            "lumMod" => hsl[2] *= v,
                            "lumOff" => hsl[2] += v,
                            _ => hsl[1] *= v,
                        }
                        hsl[1] = hsl[1].clamp(0.0, 1.0);
                        hsl[2] = hsl[2].clamp(0.0, 1.0);
                        let rgb = hsl_to_rgb(hsl);
                        c = [rgb[0], rgb[1], rgb[2], c[3]];
                    }
                    "tint" => {
                        for ch in c.iter_mut().take(3) {
                            *ch = 1.0 - (1.0 - *ch) * v;
                        }
                    }
                    "shade" => {
                        for ch in c.iter_mut().take(3) {
                            *ch *= v;
                        }
                    }
                    "alpha" => c[3] = v,
                    _ => {}
                }
            }
            for ch in &mut c {
                *ch = if ch.is_finite() { ch.clamp(0.0, 1.0) } else { 0.0 };
            }
            return Some(c);
        }
        None
    }

    /// A fill element's colour: Some(None) for noFill, None when `holder` sets no fill.
    fn fill_of(&self, holder: Option<El>) -> Option<Option<Rgba>> {
        for k in holder?.kids() {
            match k.name() {
                "noFill" => return Some(None),
                "solidFill" => return Some(self.color(Some(k), None)),
                // Approximations: a gradient's first stop, a pattern's foreground.
                "gradFill" => {
                    let gs = k.path("gsLst").and_then(|l| l.kids().find(|g| g.is("gs")));
                    return Some(self.color(gs, None));
                }
                "pattFill" => return Some(self.color(k.kid("fgClr"), None)),
                "blipFill" | "grpFill" => return Some(None),
                _ => {}
            }
        }
        None
    }

    fn background(&self, out: &mut Out) -> (Option<Rgba>, Option<usize>) {
        for p in [Some(self.slide), self.layout, self.master].into_iter().flatten() {
            let Some(bg) = p.root().and_then(|r| r.path("cSld/bg")) else {
                continue;
            };
            if let Some(pr) = bg.kid("bgPr") {
                if let Some(b) = pr.kid("blipFill") {
                    let img = out.image(p, b.kid("blip").and_then(|bl| bl.rid("embed")));
                    if img.is_some() {
                        return (None, img);
                    }
                }
                if let Some(f) = self.fill_of(Some(pr)) {
                    return (f, None);
                }
            }
            if let Some(r) = bg.kid("bgRef") {
                return (self.color(Some(r), None), None);
            }
        }
        (None, None)
    }

    fn lists(&self, kind: TextKind) -> Option<El<'a>> {
        let ts = self.master.and_then(Part::root).and_then(|r| r.kid("txStyles"))?;
        match kind {
            TextKind::Title => ts.kid("titleStyle"),
            TextKind::Body => ts.kid("bodyStyle"),
            TextKind::Other => ts.kid("otherStyle"),
            TextKind::Table => None,
        }
    }

    /// The layout and master placeholders a slide (or layout) placeholder inherits from.
    fn inherited(&self, key: &(String, Option<String>), from_slide: bool) -> (Option<El<'a>>, Option<El<'a>>) {
        // Index lookups (built once per part), not scans: a slide may hold thousands of
        // placeholders and its layout thousands more.
        let at = |p: &'a Part, i: u32| p.root().map(|r| r.at(i));
        let by_type = |p: Option<&'a Part>, t: &str| -> Option<El<'a>> {
            let p = p?;
            let i = p.ph.by_type.get(t).or_else(|| p.ph.by_norm.get(norm_type(t)))?;
            at(p, *i)
        };
        if from_slide {
            let l = self.layout.and_then(|p| {
                let i = key.1.as_ref().and_then(|idx| p.ph.by_idx.get(idx))?;
                at(p, *i)
            });
            let l = l.or_else(|| by_type(self.layout, &key.0));
            let t = l.and_then(ph_of).map_or_else(|| key.0.clone(), |k| k.0);
            let m = self.master.and_then(|p| at(p, *p.ph.by_norm.get(norm_type(&t))?));
            (l, m)
        } else {
            (None, by_type(self.master, &key.0))
        }
    }

    /// Items of a part's shape tree. Master and layout placeholders are not drawn (`skip_ph`).
    fn tree(&self, part: &'a Part, skip_ph: bool, out: &mut Out) {
        let Some(tree) = part.root().and_then(|r| r.path("cSld/spTree")) else {
            return;
        };
        let from_slide = std::ptr::eq(part, self.slide);
        let mut stack: Vec<(Kids<'a>, Transform)> = vec![(tree.kids(), IDENTITY)];
        while let Some((it, t)) = stack.last_mut() {
            let t = *t;
            let Some(e) = it.next() else {
                stack.pop();
                continue;
            };
            if out.truncated && out.items.len() >= MAX_ITEMS || out.tick() {
                return;
            }
            match e.name() {
                "sp" | "cxnSp" => {
                    if skip_ph && ph_of(e).is_some() {
                        continue;
                    }
                    self.shape(e, part, from_slide, t, out);
                }
                "pic" => {
                    if skip_ph && ph_of(e).is_some() {
                        continue;
                    }
                    self.picture(e, part, from_slide, t, out);
                }
                "graphicFrame" => self.frame(e, t, out),
                "grpSp" => {
                    if stack.len() >= MAX_GROUP_DEPTH {
                        out.truncated = true;
                        continue;
                    }
                    let g = group_transform(e.path("grpSpPr/xfrm"));
                    stack.push((e.kids(), compose(t, g)));
                }
                "AlternateContent" => {
                    let pick = e.kid("Fallback").or(e.kid("Choice"));
                    if let Some(p) = pick
                        && stack.len() < MAX_GROUP_DEPTH
                    {
                        stack.push((p.kids(), t));
                    }
                }
                _ => {}
            }
        }
    }

    fn xfrm(&self, own: Option<El>, lph: Option<El>, mph: Option<El>) -> Option<(Rect, f64, bool, bool)> {
        let x = own
            .filter(|x| x.kid("off").is_some())
            .or(lph.and_then(|l| l.path("spPr/xfrm")).filter(|x| x.kid("off").is_some()))
            .or(mph.and_then(|m| m.path("spPr/xfrm")).filter(|x| x.kid("off").is_some()))?;
        let off = x.kid("off")?;
        let ext = x.kid("ext")?;
        let r = Rect {
            x: emu(off.attr("x")).unwrap_or(0.0),
            y: emu(off.attr("y")).unwrap_or(0.0),
            w: emu(ext.attr("cx")).unwrap_or(0.0).max(0.0),
            h: emu(ext.attr("cy")).unwrap_or(0.0).max(0.0),
        };
        let rot = x.num("rot").map(|v| (v / 60_000.0) % 360.0).unwrap_or(0.0);
        let flip = |n| matches!(x.attr(n), Some("1" | "true"));
        Some((r, rot, flip("flipH"), flip("flipV")))
    }

    fn shape(&self, sp: El<'a>, part: &'a Part, from_slide: bool, t: Transform, out: &mut Out) {
        let key = ph_of(sp);
        let (lph, mph) = match &key {
            Some(k) => self.inherited(k, from_slide),
            None => (None, None),
        };
        let sp_pr = sp.kid("spPr");
        let Some((rect, rotation, flip_h, flip_v)) =
            self.xfrm(sp_pr.and_then(|s| s.kid("xfrm")), lph, mph)
        else {
            return;
        };
        let style = sp.kid("style");
        let geom = geometry(sp_pr, sp.is("cxnSp"));
        let fill = self
            .fill_of(sp_pr)
            .or_else(|| self.fill_of(lph.and_then(|l| l.kid("spPr"))))
            .or_else(|| self.fill_of(mph.and_then(|m| m.kid("spPr"))))
            .unwrap_or_else(|| {
                style
                    .and_then(|s| s.kid("fillRef"))
                    .filter(|r| r.attr("idx").is_some_and(|i| i != "0"))
                    .and_then(|r| self.color(Some(r), None))
            });
        let line = self.line(sp_pr, lph, mph, style);
        let font_ref = style
            .and_then(|s| s.kid("fontRef"))
            .and_then(|r| self.color(Some(r), None));
        let kind = match &key {
            Some((t, _)) if norm_type(t) == "title" => TextKind::Title,
            Some((t, _)) if matches!(t.as_str(), "dt" | "ftr" | "sldNum" | "hdr") => TextKind::Other,
            Some(_) => TextKind::Body,
            None => TextKind::Other,
        };
        let text = sp
            .kid("txBody")
            .and_then(|tx| self.text_box(tx, kind, lph, mph, font_ref, false, out));
        // A geometry this reader cannot draw still shows its text.
        if geom == Geom::Unsupported && text.is_none() {
            return;
        }
        out.push(Item {
            transform: t,
            kind: ItemKind::Shape(Shape {
                rect,
                rotation,
                flip_h,
                flip_v,
                geom,
                fill,
                line,
                text,
            }),
        });
        let _ = part;
    }

    fn line(&self, sp_pr: Option<El>, lph: Option<El>, mph: Option<El>, style: Option<El>) -> Option<(Rgba, f64)> {
        let lns = [sp_pr.and_then(|s| s.kid("ln")), lph.and_then(|l| l.path("spPr/ln")), mph.and_then(|m| m.path("spPr/ln"))];
        let width = lns.iter().flatten().find_map(|l| l.num("w")).map(|w| w / EMU_PER_PT);
        for ln in lns.iter().flatten() {
            if let Some(f) = self.fill_of(Some(*ln)) {
                return f.map(|c| (c, width.unwrap_or(0.75).clamp(0.0, 200.0)));
            }
        }
        let r = style.and_then(|s| s.kid("lnRef"))?;
        let idx: usize = r.attr("idx")?.parse().ok()?;
        if idx == 0 {
            return None;
        }
        let c = self.color(Some(r), None)?;
        let w = width.unwrap_or_else(|| self.theme.lines.get(idx - 1).copied().unwrap_or(0.75));
        Some((c, w.clamp(0.0, 200.0)))
    }

    fn picture(&self, pic: El<'a>, part: &'a Part, from_slide: bool, t: Transform, out: &mut Out) {
        let key = ph_of(pic);
        let (lph, mph) = match &key {
            Some(k) => self.inherited(k, from_slide),
            None => (None, None),
        };
        let Some((rect, rotation, flip_h, flip_v)) =
            self.xfrm(pic.path("spPr/xfrm"), lph, mph)
        else {
            return;
        };
        let blip_fill = pic.kid("blipFill");
        let Some(image) = out.image(part, blip_fill.and_then(|b| b.kid("blip")).and_then(|b| b.rid("embed"))) else {
            return;
        };
        let mut crop = [0.0; 4];
        if let Some(src) = blip_fill.and_then(|b| b.kid("srcRect")) {
            for (i, n) in "ltrb".split_inclusive(|_| true).enumerate() {
                crop[i] = (pct(src.attr(n)).unwrap_or(0.0) / 100_000.0).clamp(-1.0, 1.0);
            }
        }
        out.push(Item {
            transform: t,
            kind: ItemKind::Picture(Picture {
                rect,
                rotation,
                flip_h,
                flip_v,
                image,
                crop,
            }),
        });
    }

    /// A table frame as one shape per cell (charts and other frames are skipped).
    fn frame(&self, gf: El<'a>, t: Transform, out: &mut Out) {
        let Some(tbl) = gf.path("graphic/graphicData/tbl") else {
            return;
        };
        let Some((r, ..)) = self.xfrm(gf.kid("xfrm"), None, None) else {
            return;
        };
        let cols: Vec<f64> = tbl
            .kid("tblGrid")
            .map(|g| g.kids().filter(|c| c.is("gridCol")).map(|c| emu(c.attr("w")).unwrap_or(0.0).max(0.0)).collect())
            .unwrap_or_default();
        let pr = tbl.kid("tblPr");
        let flag = |n| pr.and_then(|p| p.attr(n)).is_some_and(|v| v == "1" || v == "true");
        let (first, band) = (flag("firstRow"), flag("bandRow"));
        let style_id = pr
            .and_then(|p| p.kid("tableStyleId"))
            .map(|s| s.text().trim())
            .and_then(short_id)
            .map(str::to_string);
        let plain = matches!(
            style_id.as_deref(),
            Some("{2D5ABB26-0587-4C30-8999-92F81FD0307C}" | "{5940675A-B579-460E-94D1-54222C63F5DA}")
        );
        let accent = self.scheme("accent1").unwrap_or([0.27, 0.45, 0.77]);
        let tint = |v: f64| [1.0 - (1.0 - accent[0]) * v, 1.0 - (1.0 - accent[1]) * v, 1.0 - (1.0 - accent[2]) * v, 1.0];
        let white = [1.0, 1.0, 1.0, 1.0];
        let rows: Vec<El<'a>> = tbl.kids().filter(|k| k.is("tr")).collect();
        let heights: Vec<f64> = rows.iter().map(|tr| emu(tr.attr("h")).unwrap_or(0.0).max(0.0)).collect();
        let mut cells = 0usize;
        let mut y = r.y;
        for (ri, tr) in rows.iter().enumerate() {
            let mut x = r.x;
            let mut ci = 0usize;
            for tc in tr.kids().filter(|k| k.is("tc")) {
                if ci >= cols.len() {
                    break;
                }
                let span = tc.num("gridSpan").map(|v| v.clamp(1.0, 1000.0) as usize).unwrap_or(1).min(cols.len() - ci);
                let w: f64 = cols.get(ci..ci + span).map_or(0.0, |c| c.iter().sum());
                let merged = |n| matches!(tc.attr(n), Some("1" | "true"));
                let covered = merged("hMerge") || merged("vMerge");
                if !covered {
                    cells += 1;
                    if cells > MAX_TABLE_CELLS {
                        out.truncated = true;
                        return;
                    }
                    let rspan = tc.num("rowSpan").map(|v| v.clamp(1.0, 1000.0) as usize).unwrap_or(1);
                    let h: f64 = heights.iter().skip(ri).take(rspan).sum();
                    let header = first && ri == 0;
                    let tc_pr = tc.kid("tcPr");
                    let explicit = self.fill_of(tc_pr);
                    let fill = match explicit {
                        Some(f) => f,
                        None if plain => None,
                        None if header => Some([accent[0], accent[1], accent[2], 1.0]),
                        None if band && (ri + usize::from(!first)) % 2 == 1 => Some(tint(0.4)),
                        None => Some(tint(0.2)),
                    };
                    let line = if plain {
                        style_id.as_deref().filter(|s| s.starts_with("{5940675A")).map(|_| ([0.0, 0.0, 0.0, 1.0], 0.75))
                    } else {
                        Some((white, 1.0))
                    };
                    let default_color = (header && !plain).then_some(white);
                    let text = tc.kid("txBody").and_then(|tx| {
                        let mut b = self.text_box(tx, TextKind::Table, None, None, default_color, header && !plain, out)?;
                        let m = |n: &str, d: f64| tc_pr.and_then(|p| emu(p.attr(n))).unwrap_or(d);
                        b.insets = [m("marL", 7.2), m("marT", 3.6), m("marR", 7.2), m("marB", 3.6)];
                        b.anchor = match tc_pr.and_then(|p| p.attr("anchor")) {
                            Some("ctr") => Anchor::Middle,
                            Some("b") => Anchor::Bottom,
                            _ => Anchor::Top,
                        };
                        Some(b)
                    });
                    out.push(Item {
                        transform: t,
                        kind: ItemKind::Shape(Shape {
                            rect: Rect { x, y, w, h },
                            rotation: 0.0,
                            flip_h: false,
                            flip_v: false,
                            geom: Geom::Rect,
                            fill,
                            line,
                            text,
                        }),
                    });
                }
                x += w;
                ci += span;
            }
            y += heights.get(ri).copied().unwrap_or(0.0);
        }
    }

    /// Text of a shape or cell, styled level by level.
    #[allow(clippy::too_many_arguments)]
    fn text_box(
        &self,
        tx: El<'a>,
        kind: TextKind,
        lph: Option<El<'a>>,
        mph: Option<El<'a>>,
        default_color: Option<Rgba>,
        default_bold: bool,
        out: &mut Out,
    ) -> Option<TextBox> {
        let inherited: Vec<El<'a>> = [
            self.defaults,
            self.lists(kind),
            mph.and_then(|m| m.path("txBody/lstStyle")),
            lph.and_then(|l| l.path("txBody/lstStyle")),
        ]
        .into_iter()
        .flatten()
        .collect();
        let own_list = tx.kid("lstStyle");
        let body_prs: Vec<El<'a>> = [
            mph.and_then(|m| m.path("txBody/bodyPr")),
            lph.and_then(|l| l.path("txBody/bodyPr")),
            tx.kid("bodyPr"),
        ]
        .into_iter()
        .flatten()
        .collect();
        let bp = |n: &str| body_prs.iter().rev().find_map(|b| b.attr(n));
        let ins = |n: &str, d: f64| emu(bp(n)).map(|v| v.clamp(0.0, MAX_COORD)).unwrap_or(d);
        let insets = [ins("lIns", 7.2), ins("tIns", 3.6), ins("rIns", 7.2), ins("bIns", 3.6)];
        let anchor = match bp("anchor") {
            Some("ctr") => Anchor::Middle,
            Some("b") => Anchor::Bottom,
            _ => Anchor::Top,
        };
        let wrap = bp("wrap") != Some("none");
        let autofit = tx.kid("bodyPr").and_then(|b| b.kid("normAutofit"));
        let scale = autofit
            .and_then(|a| pct(a.attr("fontScale")))
            .map(|v| (v / 100_000.0).clamp(0.05, 1.0))
            .unwrap_or(1.0);
        let reduce = autofit
            .and_then(|a| pct(a.attr("lnSpcReduction")))
            .map(|v| (v / 100_000.0).clamp(0.0, 0.9))
            .unwrap_or(0.0);
        let tx1 = self.scheme("tx1").map(|c| [c[0], c[1], c[2], 1.0]).unwrap_or([0.0, 0.0, 0.0, 1.0]);
        let mut counters = [0u32; 9];
        let mut paras = Vec::new();
        for p in tx.kids().filter(|k| k.is("p")) {
            if out.tick() {
                return None;
            }
            let ppr = p.kid("pPr");
            let lvl = ppr.and_then(|p| p.num("lvl")).map(|v| v.clamp(0.0, 8.0) as usize).unwrap_or(0).min(8);
            // "lvl1pPr" … "lvl9pPr" (built, not formatted: format pieces are relocated data).
            let mut lvl_name = String::from("lvl");
            lvl_name.push(char::from(b'1' + lvl as u8));
            lvl_name.push_str("pPr");
            let lvl_name = lvl_name.as_str();
            let mut props: Vec<El<'a>> = Vec::new();
            for l in &inherited {
                props.extend(l.kid("defPPr"));
                props.extend(l.kid(lvl_name));
            }
            let n_inherited = props.len();
            if let Some(o) = own_list {
                props.extend(o.kid("defPPr"));
                props.extend(o.kid(lvl_name));
            }
            props.extend(ppr);
            let pa = |n: &str| props.iter().rev().find_map(|e| e.attr(n));
            let child = |n: &str| props.iter().rev().find_map(|e| e.kid(n));
            let def_r: Vec<El<'a>> = props.iter().filter_map(|e| e.kid("defRPr")).collect();
            let inh = props.get(..n_inherited).unwrap_or(&[]);
            let own = props.get(n_inherited..).unwrap_or(&[]);
            let own_def: Vec<El<'a>> = own.iter().filter_map(|e| e.kid("defRPr")).collect();
            let inh_def: Vec<El<'a>> = inh.iter().filter_map(|e| e.kid("defRPr")).collect();
            // Faces seen in this paragraph, shared by its runs (one copy each).
            let faces: std::cell::RefCell<Vec<(&'a str, Arc<str>)>> = Default::default();
            let run = |rpr: Option<El<'a>>| -> TextRun {
                let mut rs = def_r.clone();
                rs.extend(rpr);
                let ra = |n: &str| rs.iter().rev().find_map(|e| e.attr(n));
                let size = (pct(ra("sz")).unwrap_or(1800.0) / 100.0 * scale).clamp(1.0, 4000.0);
                let on = |v: Option<&str>| matches!(v, Some("1" | "true"));
                let face = rs
                    .iter()
                    .rev()
                    .find_map(|e| e.kid("latin").and_then(|l| l.attr("typeface")))
                    .and_then(face)
                    .unwrap_or("+mn-lt");
                let font = match face {
                    "+mj-lt" => self.theme.major.clone(),
                    "+mn-lt" | "" => self.theme.minor.clone(),
                    f => {
                        let mut faces = faces.borrow_mut();
                        match faces.iter().find(|(k, _)| *k == f) {
                            Some((_, r)) => r.clone(),
                            None => {
                                let r: Arc<str> = Arc::from(f);
                                if faces.len() < 16 {
                                    faces.push((f, r.clone()));
                                }
                                r
                            }
                        }
                    }
                };
                let mut own: Vec<El<'a>> = own_def.clone();
                own.extend(rpr);
                let color = own
                    .iter()
                    .rev()
                    .find_map(|e| self.color(e.kid("solidFill"), None))
                    .or(default_color)
                    .or_else(|| inh_def.iter().rev().find_map(|e| self.color(e.kid("solidFill"), None)))
                    .unwrap_or(tx1);
                TextRun {
                    text: String::new(),
                    font,
                    size,
                    bold: ra("b").map_or(default_bold, |v| on(Some(v))),
                    italic: on(ra("i")),
                    underline: ra("u").is_some_and(|u| u != "none"),
                    strike: ra("strike").is_some_and(|s| s != "noStrike"),
                    color,
                }
            };
            let caps = |rpr: Option<El<'a>>| {
                def_r.iter().copied().chain(rpr).rev().find_map(|e| e.attr("cap")) == Some("all")
            };
            let mut runs: Vec<TextRun> = Vec::new();
            for r in p.kids() {
                let (rpr, text) = match r.name() {
                    "r" => (r.kid("rPr"), r.kid("t").map(|t| t.text().to_string()).unwrap_or_default()),
                    "br" => (r.kid("rPr"), "\u{2028}".to_string()),
                    "fld" => {
                        let t = if r.attr("type") == Some("slidenum") {
                            self.number.to_string()
                        } else {
                            r.kid("t").map(|t| t.text().to_string()).unwrap_or_default()
                        };
                        (r.kid("rPr"), t)
                    }
                    _ => continue,
                };
                // Every run costs at least a little against the slide's text budget, so a slide
                // of millions of empty runs stops too.
                let cost = text.len().max(16);
                if out.text.saturating_add(cost) > MAX_SLIDE_TEXT {
                    out.truncated = true;
                    break;
                }
                out.text += cost;
                let text = if caps(rpr) { text.to_uppercase() } else { text };
                let mut tr = run(rpr);
                tr.text = text;
                runs.push(tr);
            }
            let end_size = run(p.kid("endParaRPr")).size;
            let has_text = runs.iter().any(|r| !r.text.trim().is_empty());
            // Numbering restarts below a shallower paragraph.
            for c in counters.iter_mut().skip(lvl + 1) {
                *c = 0;
            }
            let bu = props
                .iter()
                .rev()
                .find(|e| e.kids().any(|k| matches!(k.name(), "buNone" | "buChar" | "buAutoNum" | "buBlip")));
            let mut bullet = None;
            match bu {
                Some(b) if has_text && b.kid("buNone").is_none() => {
                    let text = if let Some(a) = b.kid("buAutoNum") {
                        let start = a.num("startAt").map(|v| v.clamp(1.0, 1e6) as u32).unwrap_or(1);
                        counters[lvl] = if counters[lvl] == 0 { start } else { counters[lvl].saturating_add(1) };
                        autonum(a.attr("type").unwrap_or("arabicPeriod"), counters[lvl])
                    } else {
                        counters[lvl] = 0;
                        let ch = b.kid("buChar").and_then(|c| c.attr("char")).unwrap_or("•");
                        let font = child("buFont").and_then(|f| f.attr("typeface")).and_then(face);
                        super::doc::bullet_char(ch, font)
                    };
                    let color = self.color(child("buClr"), None);
                    let scale = child("buSzPct")
                        .and_then(|s| pct(s.attr("val")))
                        .map(|v| (v / 100_000.0).clamp(0.25, 4.0))
                        .unwrap_or(1.0);
                    bullet = Some(Bullet { text, color, scale });
                }
                _ => counters[lvl] = 0,
            }
            let first_size = runs.first().map_or(end_size, |r| r.size);
            let spacing = |n: &str| -> Option<f64> {
                let s = child(n)?;
                if let Some(p) = s.kid("spcPts") {
                    return pct(p.attr("val")).map(|v| v / 100.0);
                }
                s.kid("spcPct").and_then(|p| pct(p.attr("val"))).map(|v| v / 100_000.0 * first_size * 1.2)
            };
            let (mut line_multiple, mut line_exact) = (None, None);
            if let Some(ls) = child("lnSpc") {
                if let Some(p) = ls.kid("spcPct").and_then(|p| pct(p.attr("val"))) {
                    line_multiple = Some((p / 100_000.0 * (1.0 - reduce)).clamp(0.1, 10.0));
                } else if let Some(p) = ls.kid("spcPts").and_then(|p| pct(p.attr("val"))) {
                    line_exact = Some((p / 100.0).clamp(1.0, 4000.0));
                }
            } else if reduce > 0.0 {
                line_multiple = Some(1.0 - reduce);
            }
            let margin_left = emu(pa("marL")).unwrap_or(0.0).clamp(0.0, MAX_COORD);
            let indent = emu(pa("indent")).unwrap_or(0.0);
            paras.push(TextPara {
                align: match pa("algn") {
                    Some("ctr") => Align::Center,
                    Some("r") => Align::Right,
                    Some("just" | "dist") => Align::Justify,
                    _ => Align::Left,
                },
                margin_left,
                indent,
                before: spacing("spcBef").unwrap_or(0.0).clamp(0.0, 4000.0) * scale.max(0.5),
                after: spacing("spcAft").unwrap_or(0.0).clamp(0.0, 4000.0),
                line_multiple,
                line_exact,
                bullet,
                runs,
                end_size,
            });
            if out.truncated && out.text >= MAX_SLIDE_TEXT {
                break;
            }
        }
        if paras.iter().all(|p| p.runs.iter().all(|r| r.text.is_empty())) {
            return None;
        }
        Some(TextBox {
            insets,
            anchor,
            wrap,
            paras,
        })
    }
}

fn autonum(kind: &str, n: u32) -> String {
    let (num, rest) = if let Some(r) = kind.strip_prefix("arabic") {
        (n.to_string(), r)
    } else if let Some(r) = kind.strip_prefix("alphaLc") {
        (letters(n, b'a'), r)
    } else if let Some(r) = kind.strip_prefix("alphaUc") {
        (letters(n, b'A'), r)
    } else if let Some(r) = kind.strip_prefix("romanLc") {
        (roman(n).to_lowercase(), r)
    } else if let Some(r) = kind.strip_prefix("romanUc") {
        (roman(n), r)
    } else {
        (n.to_string(), "Period")
    };
    match rest {
        "ParenR" => num + ")",
        "ParenBoth" => String::from("(") + &num + ")",
        "Plain" => num,
        _ => num + ".",
    }
}

/// child → parent coordinates of a group (`off`/`ext` of the group, `chOff`/`chExt` of its
/// children).
fn group_transform(x: Option<El>) -> Transform {
    let Some(x) = x else { return IDENTITY };
    let g = |e: &str, a: &str| x.kid(e).and_then(|k| emu(k.attr(a)));
    let (Some(ox), Some(oy)) = (g("off", "x"), g("off", "y")) else {
        return IDENTITY;
    };
    let (cx, cy) = (g("chOff", "x").unwrap_or(ox), g("chOff", "y").unwrap_or(oy));
    let ratio = |a: Option<f64>, b: Option<f64>| match (a, b) {
        (Some(a), Some(b)) if b.abs() > 1e-9 => (a / b).clamp(-1e4, 1e4),
        _ => 1.0,
    };
    let sx = ratio(g("ext", "cx"), g("chExt", "cx"));
    let sy = ratio(g("ext", "cy"), g("chExt", "cy"));
    [sx, 0.0, 0.0, sy, ox - cx * sx, oy - cy * sy]
}

fn adj(sp_pr: Option<El>, name: &str, default: f64) -> f64 {
    sp_pr
        .and_then(|s| s.path("prstGeom/avLst"))
        .and_then(|l| l.kids().find(|g| g.attr("name") == Some(name)))
        .and_then(|g| g.attr("fmla"))
        .and_then(|f| f.strip_prefix("val "))
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(default)
}

fn poly(points: &[(f64, f64)]) -> Geom {
    let mut v = Vec::with_capacity(points.len() + 1);
    for (i, &(x, y)) in points.iter().enumerate() {
        v.push(if i == 0 { PathCmd::Move(x, y) } else { PathCmd::Line(x, y) });
    }
    v.push(PathCmd::Close);
    Geom::Path(v)
}

/// A shape's geometry: preset shapes this reader knows, else custom geometry, else
/// `Unsupported`.
fn geometry(sp_pr: Option<El>, connector: bool) -> Geom {
    if let Some(c) = sp_pr.and_then(|s| s.kid("custGeom")) {
        return custom(c);
    }
    let prst = sp_pr
        .and_then(|s| s.kid("prstGeom"))
        .and_then(|g| g.attr("prst"))
        .unwrap_or(if connector { "line" } else { "rect" });
    match prst {
        "rect" => Geom::Rect,
        "roundRect" => Geom::RoundRect((adj(sp_pr, "adj", 16_667.0) / 100_000.0).clamp(0.0, 0.5)),
        "ellipse" => Geom::Ellipse,
        "line" | "straightConnector1" | "bentConnector2" | "bentConnector3" | "curvedConnector3" => Geom::Line,
        "triangle" => {
            let a = (adj(sp_pr, "adj", 50_000.0) / 100_000.0).clamp(0.0, 1.0);
            poly(&[(a, 0.0), (1.0, 1.0), (0.0, 1.0)])
        }
        "rtTriangle" => poly(&[(0.0, 0.0), (1.0, 1.0), (0.0, 1.0)]),
        "diamond" => poly(&[(0.5, 0.0), (1.0, 0.5), (0.5, 1.0), (0.0, 0.5)]),
        "parallelogram" => poly(&[(0.25, 0.0), (1.0, 0.0), (0.75, 1.0), (0.0, 1.0)]),
        "trapezoid" => poly(&[(0.25, 0.0), (0.75, 0.0), (1.0, 1.0), (0.0, 1.0)]),
        "pentagon" | "homePlate" => poly(&[(0.0, 0.0), (0.8, 0.0), (1.0, 0.5), (0.8, 1.0), (0.0, 1.0)]),
        "chevron" => poly(&[(0.0, 0.0), (0.8, 0.0), (1.0, 0.5), (0.8, 1.0), (0.0, 1.0), (0.2, 0.5)]),
        "rightArrow" => poly(&[(0.0, 0.25), (0.6, 0.25), (0.6, 0.0), (1.0, 0.5), (0.6, 1.0), (0.6, 0.75), (0.0, 0.75)]),
        "leftArrow" => poly(&[(1.0, 0.25), (0.4, 0.25), (0.4, 0.0), (0.0, 0.5), (0.4, 1.0), (0.4, 0.75), (1.0, 0.75)]),
        "hexagon" => poly(&[(0.25, 0.0), (0.75, 0.0), (1.0, 0.5), (0.75, 1.0), (0.25, 1.0), (0.0, 0.5)]),
        "octagon" => poly(&[(0.29, 0.0), (0.71, 0.0), (1.0, 0.29), (1.0, 0.71), (0.71, 1.0), (0.29, 1.0), (0.0, 0.71), (0.0, 0.29)]),
        "plus" => poly(&[(0.25, 0.0), (0.75, 0.0), (0.75, 0.25), (1.0, 0.25), (1.0, 0.75), (0.75, 0.75), (0.75, 1.0), (0.25, 1.0), (0.25, 0.75), (0.0, 0.75), (0.0, 0.25), (0.25, 0.25)]),
        _ => Geom::Unsupported,
    }
}

/// Custom geometry: each path scaled from its own `w`×`h` box to 0–1. Arcs become short lines.
fn custom(c: El) -> Geom {
    let mut cmds = Vec::new();
    let Some(list) = c.kid("pathLst") else {
        return Geom::Unsupported;
    };
    for path in list.kids().filter(|p| p.is("path")) {
        let w = path.num("w").filter(|v| *v > 0.0).unwrap_or(1.0);
        let h = path.num("h").filter(|v| *v > 0.0).unwrap_or(1.0);
        let pt = |e: El| -> (f64, f64) {
            let v = |n| e.num(n).unwrap_or(0.0);
            ((v("x") / w).clamp(-1e3, 1e3), (v("y") / h).clamp(-1e3, 1e3))
        };
        let pts = |e: El| -> Vec<(f64, f64)> { e.kids().filter(|k| k.is("pt")).map(pt).collect() };
        let mut cur = (0.0, 0.0);
        for k in path.kids() {
            if cmds.len() >= MAX_PATH_CMDS {
                return Geom::Path(cmds);
            }
            match k.name() {
                "moveTo" => {
                    if let Some(&p) = pts(k).first() {
                        cmds.push(PathCmd::Move(p.0, p.1));
                        cur = p;
                    }
                }
                "lnTo" => {
                    if let Some(&p) = pts(k).first() {
                        cmds.push(PathCmd::Line(p.0, p.1));
                        cur = p;
                    }
                }
                "quadBezTo" => {
                    if let [a, b, ..] = pts(k)[..] {
                        cmds.push(PathCmd::Quad(a.0, a.1, b.0, b.1));
                        cur = b;
                    }
                }
                "cubicBezTo" => {
                    if let [a, b, c, ..] = pts(k)[..] {
                        cmds.push(PathCmd::Cubic(a.0, a.1, b.0, b.1, c.0, c.1));
                        cur = c;
                    }
                }
                "arcTo" => {
                    let wr = k.num("wR").unwrap_or(0.0) / w;
                    let hr = k.num("hR").unwrap_or(0.0) / h;
                    let st = k.num("stAng").unwrap_or(0.0) / 60_000.0;
                    let sw = (k.num("swAng").unwrap_or(0.0) / 60_000.0).clamp(-720.0, 720.0);
                    let rad = |d: f64| d.to_radians();
                    let cx = cur.0 - wr * rad(st).cos();
                    let cy = cur.1 - hr * rad(st).sin();
                    let steps = ((sw.abs() / 15.0).ceil() as usize).clamp(1, 48);
                    for i in 1..=steps {
                        if cmds.len() >= MAX_PATH_CMDS {
                            break;
                        }
                        let a = rad(st + sw * i as f64 / steps as f64);
                        let p = (cx + wr * a.cos(), cy + hr * a.sin());
                        cmds.push(PathCmd::Line(p.0, p.1));
                        cur = p;
                    }
                }
                "close" => cmds.push(PathCmd::Close),
                _ => {}
            }
        }
    }
    if cmds.is_empty() {
        Geom::Unsupported
    } else {
        Geom::Path(cmds)
    }
}
