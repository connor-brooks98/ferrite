//! Text, code, JSON and Markdown renderers.
//!
//! `prepare` (background queue) reads and decodes the file (UTF-8/UTF-16, else NSString's
//! encoding detection), pretty-prints JSON, highlights code, parses Markdown and decodes its local
//! images, all into plain Rust data. `into_view` (main thread) builds the `NSAttributedString` and
//! a read-only, selectable `NSTextView` in an `NSScrollView`. The text view uses TextKit 1, which
//! `NSTextTable` and the line-number ruler need.

use crate::apple::{SCALE, check, decode_file, ns_image, rect, to_quicklook};
use crate::{Facts, Prepared, Purpose, Renderer, Request};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAttributedStringAttachmentConveniences, NSAutoresizingMaskOptions, NSBezierPath, NSColor,
    NSFont, NSFontDescriptorSymbolicTraits, NSImage, NSMutableParagraphStyle, NSParagraphStyle,
    NSRulerOrientation, NSRulerView, NSScrollView, NSStringDrawing, NSTextAlignment,
    NSTextAttachment, NSTextBlock, NSTextBlockLayer, NSTextBlockValueType, NSTextTab, NSTextTable,
    NSTextStorage, NSTextTableBlock, NSTextView, NSView,
};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::CGImage;
use objc2_foundation::{
    MainThreadMarker, NSArray, NSAttributedString, NSAttributedStringKey, NSData, NSDictionary,
    NSMutableAttributedString, NSNumber, NSObjectProtocol, NSPoint, NSRange, NSRect, NSRectEdge,
    NSSize, NSString, NSURL, NSUTF8StringEncoding,
};
use preview::markdown::{Align, Block, Inline, ListItem};
use preview::text::{Span, Theme, highlight, pretty_json, read_text};
use preview::{Cancel, Error, Kind, Limits};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

const CODE_PT: f64 = 12.0;
const BODY_PT: f64 = 13.0;
const FOOTNOTE_PT: f64 = 11.0;
const HEADING_PT: [f64; 6] = [24.0, 20.0, 17.0, 15.0, 13.0, 13.0];
/// Text container inset on every side.
const INSET: f64 = 8.0;
const LIST_INDENT: f64 = 22.0;
const QUOTE_INDENT: f64 = 16.0;
/// The pane shows only the top of a file; highlighting more would only cost time.
const PANE_HIGHLIGHT_LINES: usize = 5_000;
/// Viewer text above this size is highlighted only for its first `LARGE_HIGHLIGHT_LINES` lines,
/// so building the attributed string on the main thread stays quick.
const LARGE_TEXT_BYTES: usize = 2 << 20;
const LARGE_HIGHLIGHT_LINES: usize = 20_000;
/// Markdown above this size is shown as highlighted source instead of being rendered.
const MARKDOWN_RENDER_MAX: usize = 2 << 20;
/// Highlighted lines across all code blocks of one Markdown document (highlighted off main).
const PANE_CODE_LINES: usize = 2_000;
const VIEWER_CODE_LINES: usize = 20_000;
/// Lines of one code block shown in the pane; the rest is summarised as "… N more lines".
const PANE_CODE_BLOCK_LINES: usize = 400;
/// Lines per `NSTextBlock` chunk of a code block.
const CODE_CHUNK_LINES: usize = 200;
/// Text width `attributed_markdown` fits images to.
const DEFAULT_TEXT_WIDTH: f64 = 600.0;
/// Local images decoded per Markdown document, and the bytes their bitmaps may take in total
/// (the pane stays within its memory target; beyond either limit images show their alt text).
const PANE_IMAGES: usize = 16;
const PANE_IMAGE_BYTES: usize = 12 << 20;
const VIEWER_IMAGES: usize = 64;
const VIEWER_IMAGE_BYTES: usize = 128 << 20;

macro_rules! key {
    ($k:ident) => {
        // SAFETY: reading one of AppKit's immutable attribute-name constants.
        unsafe { objc2_app_kit::$k }
    };
}

pub(crate) fn limits(p: Purpose) -> Limits {
    match p {
        Purpose::Pane => Limits::PANE,
        Purpose::Viewer => Limits::VIEWER,
    }
}

pub(crate) fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn size_label(bytes: usize) -> String {
    if bytes >= 1 << 20 {
        format!("{} MB", bytes >> 20)
    } else {
        format!("{} KB", bytes >> 10)
    }
}

fn line_count(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    text.bytes().filter(|&b| b == b'\n').count() + usize::from(!text.ends_with('\n'))
}

/// UTF-16 offset of the start of every line.
fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0];
    let mut unit = 0;
    for c in text.chars() {
        unit += c.len_utf16();
        if c == '\n' {
            starts.push(unit);
        }
    }
    if unit > 0 && starts.last() == Some(&unit) {
        starts.pop(); // no line after a final newline
    }
    starts
}

fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

// ---- reading ----

struct Loaded {
    text: String,
    encoding: String,
    truncated: bool,
}

/// UTF-8/UTF-16 via `read_text`, else whatever encoding NSString detects.
fn load(path: &Path, limit: usize, cancel: &Cancel) -> Result<Loaded, Error> {
    match read_text(path, limit, cancel) {
        Ok(d) => Ok(Loaded {
            text: d.text,
            encoding: d.encoding.to_string(),
            truncated: d.truncated,
        }),
        Err(Error::Unsupported) => detect(path, limit, cancel),
        Err(e) => Err(e),
    }
}

fn detect(path: &Path, limit: usize, cancel: &Cancel) -> Result<Loaded, Error> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    check(cancel)?;
    let truncated = bytes.len() > limit;
    bytes.truncate(limit);
    let data = NSData::with_bytes(&bytes);
    // A cut at the size limit may split the last character; only then is a lossy decode fine.
    let lossy = NSNumber::new_bool(truncated);
    // SAFETY: reading Foundation's immutable option-key constant.
    let lossy_key = unsafe { objc2_foundation::NSStringEncodingDetectionAllowLossyKey };
    let opts = NSDictionary::<NSString, AnyObject>::from_slices(&[lossy_key], &[lossy.as_ref()]);
    let mut out: Option<Retained<NSString>> = None;
    let mut used_lossy = Bool::NO;
    // SAFETY: valid data, an options dictionary of detection keys, and valid out-pointers.
    let enc = unsafe {
        NSString::stringEncodingForData_encodingOptions_convertedString_usedLossyConversion(
            &data,
            Some(&opts),
            Some(&mut out),
            &mut used_lossy,
        )
    };
    check(cancel)?;
    let Some(text) = out.filter(|_| enc != 0) else {
        return Err(Error::Unsupported);
    };
    Ok(Loaded {
        text: text.to_string(),
        encoding: NSString::localizedNameOfStringEncoding(enc).to_string(),
        truncated,
    })
}

// ---- attributes ----

type AttrDict = NSDictionary<NSAttributedStringKey, AnyObject>;

#[derive(Default)]
struct Attrs {
    keys: Vec<&'static NSAttributedStringKey>,
    values: Vec<Retained<AnyObject>>,
}

impl Attrs {
    fn set(mut self, key: &'static NSAttributedStringKey, value: Retained<AnyObject>) -> Self {
        self.keys.push(key);
        self.values.push(value);
        self
    }
    fn dict(&self) -> Retained<AttrDict> {
        let values: Vec<&AnyObject> = self.values.iter().map(|v| &**v).collect();
        NSDictionary::from_slices(&self.keys, &values)
    }
}

fn attributed(s: &str, attrs: &AttrDict) -> Retained<NSAttributedString> {
    // SAFETY: every value matches its key (fonts, colours, paragraph styles, URLs, numbers).
    unsafe {
        NSAttributedString::initWithString_attributes(
            NSAttributedString::alloc(),
            &NSString::from_str(s),
            Some(attrs),
        )
    }
}

/// System (or monospaced system) font with the given traits.
fn font(size: f64, bold: bool, italic: bool, mono: bool) -> Retained<NSFont> {
    let base = if mono {
        // SAFETY: reading AppKit's immutable weight constants.
        let weight = unsafe {
            if bold {
                objc2_app_kit::NSFontWeightBold
            } else {
                objc2_app_kit::NSFontWeightRegular
            }
        };
        NSFont::monospacedSystemFontOfSize_weight(size, weight)
    } else if bold {
        NSFont::boldSystemFontOfSize(size)
    } else {
        NSFont::systemFontOfSize(size)
    };
    if !italic {
        return base;
    }
    let d = base.fontDescriptor();
    let d = d.fontDescriptorWithSymbolicTraits(
        d.symbolicTraits() | NSFontDescriptorSymbolicTraits::TraitItalic,
    );
    NSFont::fontWithDescriptor_size(&d, size).unwrap_or(base)
}

fn srgb(rgb: [u8; 3]) -> Retained<NSColor> {
    let c = |v: u8| f64::from(v) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(c(rgb[0]), c(rgb[1]), c(rgb[2]), 1.0)
}

/// The faint fill behind code and table headers.
fn subtle_fill(dark: bool) -> Retained<NSColor> {
    if dark {
        NSColor::colorWithWhite_alpha(1.0, 0.08)
    } else {
        NSColor::colorWithWhite_alpha(0.0, 0.05)
    }
}

// ---- code ----

/// A highlight span in UTF-16 units (what NSString ranges count).
#[derive(Debug, Clone)]
pub(crate) struct Run {
    start: usize,
    len: usize,
    rgb: [u8; 3],
    bold: bool,
    italic: bool,
}

/// Convert byte-range spans to UTF-16 runs; gaps between spans stay default-coloured.
fn utf16_runs(text: &str, spans: &[Span]) -> Vec<Run> {
    let mut out = Vec::with_capacity(spans.len());
    let (mut byte, mut unit) = (0, 0);
    for s in spans {
        let r = &s.range;
        if r.start < byte || text.get(r.clone()).is_none() {
            continue;
        }
        unit += utf16_len(&text[byte..r.start]);
        let len = utf16_len(&text[r.clone()]);
        out.push(Run {
            start: unit,
            len,
            rgb: s.rgb,
            bold: s.bold,
            italic: s.italic,
        });
        unit += len;
        byte = r.end;
    }
    out
}

/// Apply `runs` (offsets relative to `at`) with code fonts of `size`.
fn apply_runs(s: &NSMutableAttributedString, at: usize, runs: &[Run], size: f64) {
    let mut cache: HashMap<([u8; 3], bool, bool), Retained<AttrDict>> = HashMap::new();
    for r in runs {
        let d = cache.entry((r.rgb, r.bold, r.italic)).or_insert_with(|| {
            Attrs::default()
                .set(
                    key!(NSFontAttributeName),
                    font(size, r.bold, r.italic, true).into(),
                )
                .set(key!(NSForegroundColorAttributeName), srgb(r.rgb).into())
                .dict()
        });
        // SAFETY: font and colour values for their keys; the range lies inside `s`.
        unsafe { s.addAttributes_range(d, NSRange::new(at + r.start, r.len)) };
    }
}

/// `text` as an NSString without copying it. Whoever takes it in (an attributed string, a text
/// storage) copies the characters into its own storage, so the full intermediate copy that
/// `NSString::from_str` makes (up to 50 MB in the viewer) is avoided.
fn utf8_view(text: &str) -> Retained<NSString> {
    // SAFETY: `text` is valid UTF-8 and outlives the returned view at every call site (the view
    // is dropped before `text`); NSString does not free the buffer.
    unsafe {
        NSString::initWithBytesNoCopy_length_encoding_freeWhenDone(
            NSString::alloc(),
            std::ptr::NonNull::new_unchecked(text.as_ptr().cast_mut().cast()),
            text.len(),
            NSUTF8StringEncoding,
            false,
        )
    }
    .unwrap_or_else(|| NSString::from_str(text))
}

/// Replace the contents of `s` with `text` in the code font, coloured by `runs`.
fn fill_code(s: &NSMutableAttributedString, text: &str, runs: &[Run]) {
    let base = Attrs::default()
        .set(
            key!(NSFontAttributeName),
            font(CODE_PT, false, false, true).into(),
        )
        .set(
            key!(NSForegroundColorAttributeName),
            NSColor::textColor().into(),
        )
        .dict();
    let view = utf8_view(text);
    s.beginEditing();
    s.replaceCharactersInRange_withString(NSRange::new(0, s.length()), &view);
    drop(view);
    // SAFETY: `base` holds values matching their keys; the range is the whole string.
    unsafe { s.setAttributes_range(Some(&base), NSRange::new(0, s.length())) };
    apply_runs(s, 0, runs, CODE_PT);
    s.endEditing();
}

/// `text` with `base` attributes and `runs` applied (code fonts of `size`). Applying runs to a
/// small string of its own and appending it is much faster than `addAttributes` on a large one.
fn styled(
    text: &str,
    base: &AttrDict,
    runs: &[Run],
    size: f64,
) -> Retained<NSMutableAttributedString> {
    let view = utf8_view(text);
    // SAFETY: `base` holds values matching their keys.
    let s = unsafe {
        NSMutableAttributedString::initWithString_attributes(
            NSMutableAttributedString::alloc(),
            &view,
            Some(base),
        )
    };
    drop(view);
    s.beginEditing();
    apply_runs(&s, 0, runs, size);
    s.endEditing();
    s
}

fn code_string(text: &str, runs: &[Run]) -> Retained<NSAttributedString> {
    let s = NSMutableAttributedString::new();
    fill_code(&s, text, runs);
    Retained::into_super(s)
}

/// `text` in the monospaced system font (12 pt), coloured by `spans` (byte ranges, as from
/// `preview::text::highlight`); text between spans keeps the default text colour.
pub fn attributed_code(
    text: &str,
    spans: &[Span],
    _mtm: MainThreadMarker,
) -> Retained<NSAttributedString> {
    code_string(text, &utf16_runs(text, spans))
}

// ---- view ----

struct RulerIvars {
    /// UTF-16 offset of each line start.
    starts: Vec<usize>,
}

define_class!(
    /// Vertical ruler showing the line number beside the first fragment of each line.
    // SAFETY: NSRulerView has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSRulerView))]
    #[thread_kind = MainThreadOnly]
    #[name = "FerriteLineNumberRuler"]
    #[ivars = RulerIvars]
    struct LineRuler;

    unsafe impl NSObjectProtocol for LineRuler {}

    impl LineRuler {
        #[unsafe(method(drawHashMarksAndLabelsInRect:))]
        fn draw_hash_marks_and_labels(&self, _rect: NSRect) {
            self.draw_numbers();
        }
    }
);

impl LineRuler {
    fn new(sv: &NSScrollView, starts: Vec<usize>, mtm: MainThreadMarker) -> Retained<Self> {
        let digits = starts.len().to_string().len().max(3);
        let this = Self::alloc(mtm).set_ivars(RulerIvars { starts });
        // SAFETY: NSRulerView's designated initialiser.
        let this: Retained<Self> = unsafe {
            msg_send![super(this), initWithScrollView: sv, orientation: NSRulerOrientation::VerticalRuler]
        };
        this.setRuleThickness(digits as f64 * 7.0 + 14.0);
        this
    }

    fn draw_numbers(&self) {
        NSColor::textBackgroundColor().setFill();
        NSBezierPath::fillRect(self.bounds());
        let Some(tv) = self
            .clientView()
            .and_then(|v| v.downcast::<NSTextView>().ok())
        else {
            return;
        };
        // SAFETY: plain getters.
        let (Some(lm), Some(tc), Some(storage)) = (
            unsafe { tv.layoutManager() },
            unsafe { tv.textContainer() },
            unsafe { tv.textStorage() },
        ) else {
            return;
        };
        let len = storage.length();
        let origin = tv.textContainerOrigin();
        let visible = tv.visibleRect();
        let in_container = NSRect::new(
            NSPoint::new(visible.origin.x - origin.x, visible.origin.y - origin.y),
            visible.size,
        );
        let glyphs = lm.glyphRangeForBoundingRect_inTextContainer(in_container, &tc);
        // SAFETY: a glyph range from the layout manager; null actual-range pointer.
        let chars = unsafe {
            lm.characterRangeForGlyphRange_actualGlyphRange(glyphs, std::ptr::null_mut())
        };
        let end = chars.location + chars.length;
        // SAFETY: reading AppKit's immutable weight constant.
        let weight = unsafe { objc2_app_kit::NSFontWeightRegular };
        let attrs = Attrs::default()
            .set(
                key!(NSFontAttributeName),
                NSFont::monospacedDigitSystemFontOfSize_weight(10.0, weight).into(),
            )
            .set(
                key!(NSForegroundColorAttributeName),
                NSColor::secondaryLabelColor().into(),
            )
            .dict();
        let width = self.ruleThickness();
        let starts = &self.ivars().starts;
        let first = starts.partition_point(|&s| s < chars.location);
        for (i, &at) in starts.iter().enumerate().skip(first) {
            if at > end || at >= len {
                break;
            }
            let glyph = lm.glyphIndexForCharacterAtIndex(at);
            // SAFETY: a valid glyph index; null effective-range pointer.
            let frag = unsafe {
                lm.lineFragmentRectForGlyphAtIndex_effectiveRange(glyph, std::ptr::null_mut())
            };
            let top =
                self.convertPoint_fromView(NSPoint::new(0.0, frag.origin.y + origin.y), Some(&tv));
            let label = NSString::from_str(&(i + 1).to_string());
            // SAFETY: font and colour attributes; drawing inside drawHashMarksAndLabelsInRect.
            unsafe {
                let size = label.sizeWithAttributes(Some(&attrs));
                label.drawAtPoint_withAttributes(
                    NSPoint::new(
                        width - size.width - 6.0,
                        top.y + (frag.size.height - size.height) / 2.0,
                    ),
                    Some(&attrs),
                );
            }
        }
    }
}

/// A read-only, selectable TextKit 1 text view showing `content`, in a scroll view of `size`.
/// `find_bar` enables ⌘F; `ruler` (line starts) adds line numbers.
pub(crate) fn text_scroll(
    content: &NSAttributedString,
    size: (f64, f64),
    find_bar: bool,
    ruler: Option<Vec<usize>>,
    mtm: MainThreadMarker,
) -> Retained<NSScrollView> {
    text_scroll_with(&|st| st.setAttributedString(content), size, find_bar, ruler, mtm)
}

/// `text_scroll`, with `fill` writing the content straight into the text view's storage.
fn text_scroll_with(
    fill: &dyn Fn(&NSTextStorage),
    size: (f64, f64),
    find_bar: bool,
    ruler: Option<Vec<usize>>,
    mtm: MainThreadMarker,
) -> Retained<NSScrollView> {
    let (w, h) = size;
    let sv = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(w, h));
    sv.setHasVerticalScroller(true);
    sv.setAutohidesScrollers(true);
    sv.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    let tv = NSTextView::initUsingTextLayoutManager(NSTextView::alloc(mtm), false);
    let cw = sv.contentSize().width;
    tv.setFrame(rect(cw, h));
    tv.setMinSize(NSSize::new(0.0, 0.0));
    tv.setMaxSize(NSSize::new(f32::MAX as f64, f32::MAX as f64));
    tv.setVerticallyResizable(true);
    tv.setHorizontallyResizable(false);
    tv.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
    tv.setTextContainerInset(NSSize::new(INSET, INSET));
    // SAFETY: plain getters.
    if let Some(tc) = unsafe { tv.textContainer() } {
        tc.setContainerSize(NSSize::new(cw, f32::MAX as f64));
        tc.setWidthTracksTextView(true);
    }
    tv.setEditable(false);
    tv.setSelectable(true);
    tv.setUsesFindBar(find_bar);
    tv.setIncrementalSearchingEnabled(find_bar);
    // SAFETY: plain getters.
    if let Some(lm) = unsafe { tv.layoutManager() } {
        lm.setAllowsNonContiguousLayout(true);
    }
    // SAFETY: plain getter.
    if let Some(storage) = unsafe { tv.textStorage() } {
        fill(&storage);
    }
    sv.setDocumentView(Some(&tv));
    if let Some(starts) = ruler {
        let r = LineRuler::new(&sv, starts, mtm);
        sv.setVerticalRulerView(Some(&r));
        sv.setHasVerticalRuler(true);
        sv.setRulersVisible(true);
        r.setClientView(Some(&tv));
    }
    sv
}

// ---- text / code / JSON renderer ----

struct TextView {
    text: String,
    runs: Vec<Run>,
    ruler: Option<Vec<usize>>,
    facts: Facts,
    size: (f64, f64),
    viewer: bool,
}

impl Prepared for TextView {
    fn facts(&self) -> Facts {
        self.facts.clone()
    }
    fn into_view(self: Box<Self>, mtm: MainThreadMarker) -> Retained<NSView> {
        // Straight into the text view's storage: no intermediate attributed string, whose
        // characters and attribute runs (another full copy of the text) would be freed again
        // at once, leaving tens of megabytes of freed blocks in the viewer's footprint.
        let (text, runs) = (&self.text, &self.runs);
        let sv = text_scroll_with(
            &|st| fill_code(st, text, runs),
            self.size,
            self.viewer,
            self.ruler,
            mtm,
        );
        Retained::into_super(sv)
    }
}

/// Highlight (when `token` names a syntax) and package `loaded` for the main thread.
fn prepare_code(
    req: &Request,
    loaded: Loaded,
    token: Option<&str>,
    mut extra: Vec<(String, String)>,
    cancel: &Cancel,
) -> Result<Box<dyn Prepared>, Error> {
    let Loaded {
        text,
        encoding,
        truncated,
    } = loaded;
    let viewer = req.purpose == Purpose::Viewer;
    let lines = line_count(&text);
    let max_lines = match req.purpose {
        Purpose::Pane => PANE_HIGHLIGHT_LINES,
        Purpose::Viewer if text.len() > LARGE_TEXT_BYTES => LARGE_HIGHLIGHT_LINES,
        Purpose::Viewer => usize::MAX,
    };
    let theme = if req.dark { Theme::Dark } else { Theme::Light };
    let spans = token.map_or_else(Vec::new, |t| highlight(&text, t, theme, max_lines, cancel));
    check(cancel)?;
    let runs = utf16_runs(&text, &spans);
    let mut facts = vec![
        ("Encoding".to_string(), encoding),
        (
            "Lines".to_string(),
            format!("{}{}", thousands(lines), if truncated { "+" } else { "" }),
        ),
    ];
    if truncated {
        facts.push((
            "Shown".into(),
            format!("First {}", size_label(limits(req.purpose).text_bytes)),
        ));
    }
    if !spans.is_empty() && lines > max_lines {
        facts.push((
            "Highlighting".into(),
            format!("First {} lines", thousands(max_lines)),
        ));
    }
    facts.append(&mut extra);
    let ruler = (viewer && token.is_some()).then(|| line_starts(&text));
    check(cancel)?;
    Ok(Box::new(TextView {
        text,
        runs,
        ruler,
        facts: Facts(facts),
        size: req.size,
        viewer,
    }))
}

/// Plain text, source code (highlighted by extension) and JSON (pretty-printed when valid).
pub struct Text;

impl Renderer for Text {
    fn name(&self) -> &'static str {
        "text"
    }
    fn supports(&self, kind: &Kind, _: Purpose) -> bool {
        matches!(kind, Kind::Text | Kind::Code(_) | Kind::Json)
    }
    fn prepare(&self, req: &Request, cancel: &Cancel) -> Result<Box<dyn Prepared>, Error> {
        check(cancel)?;
        let mut loaded = match load(&req.path, limits(req.purpose).text_bytes, cancel) {
            Err(Error::Unsupported) => return to_quicklook(req, cancel),
            r => r?,
        };
        let token = match &req.kind {
            Kind::Code(t) => Some(t.as_str()),
            Kind::Json => Some("json"),
            _ => None,
        };
        if req.kind == Kind::Json
            && !loaded.truncated
            && let Some(pretty) = pretty_json(&loaded.text)
        {
            loaded.text = pretty;
        }
        check(cancel)?;
        prepare_code(req, loaded, token, Vec::new(), cancel)
    }
}

// ---- Markdown ----

/// A decoded local image and its natural size (one point per pixel).
struct Pic {
    image: Retained<NSImage>,
    size: NSSize,
}

fn pic(cg: &CGImage, size: NSSize) -> Pic {
    Pic {
        image: ns_image(cg, Some(size)),
        size,
    }
}

/// Fit `size` into `max_w` points of width, keeping the aspect ratio; never enlarge.
fn fit(size: NSSize, max_w: f64) -> NSSize {
    let max_w = max_w.max(16.0);
    if size.width > max_w && size.width > 0.0 {
        NSSize::new(max_w, size.height * max_w / size.width)
    } else {
        size
    }
}

type ImageSource<'a> = dyn FnMut(&Path) -> Option<Pic> + 'a;

#[derive(Clone)]
struct Ctx {
    indent: f64,
    secondary: bool,
    size: f64,
    /// List nesting depth (picks the bullet).
    depth: usize,
}

/// Inline attributes shared by a paragraph's runs.
struct Base {
    size: f64,
    bold: bool,
    color: Retained<NSColor>,
    style: Retained<NSParagraphStyle>,
}

struct Style<'b> {
    first: f64,
    head: f64,
    before: f64,
    after: f64,
    tab: Option<f64>,
    align: NSTextAlignment,
    blocks: &'b [Retained<NSTextBlock>],
}

impl Style<'_> {
    fn indented(indent: f64, after: f64) -> Self {
        Style {
            first: indent,
            head: indent,
            before: 0.0,
            after,
            tab: None,
            align: NSTextAlignment::Natural,
            blocks: &[],
        }
    }
    fn build(&self) -> Retained<NSParagraphStyle> {
        let s = NSMutableParagraphStyle::new();
        s.setFirstLineHeadIndent(self.first);
        s.setHeadIndent(self.head);
        s.setParagraphSpacingBefore(self.before);
        s.setParagraphSpacing(self.after);
        s.setAlignment(self.align);
        if let Some(t) = self.tab {
            // SAFETY: empty options dictionary.
            let tab = unsafe {
                NSTextTab::initWithTextAlignment_location_options(
                    NSTextTab::alloc(),
                    NSTextAlignment::Natural,
                    t,
                    &NSDictionary::new(),
                )
            };
            s.setTabStops(Some(&NSArray::from_retained_slice(&[tab])));
        }
        if !self.blocks.is_empty() {
            s.setTextBlocks(&NSArray::from_retained_slice(self.blocks));
        }
        Retained::into_super(s)
    }
}

/// One chunk of a code block's background; the first and last chunks carry the outer padding.
fn code_block(dark: bool, indent: f64, first: bool, last: bool) -> Retained<NSTextBlock> {
    let block = NSTextBlock::new();
    // Without a width a block shrinks to its narrowest content.
    block.setContentWidth_type(100.0, NSTextBlockValueType::PercentageValueType);
    block.setBackgroundColor(Some(&subtle_fill(dark)));
    let abs = NSTextBlockValueType::AbsoluteValueType;
    let pad = |on: bool| if on { 8.0 } else { 0.0 };
    for (layer, edge, v) in [
        (NSTextBlockLayer::Padding, NSRectEdge::MinX, 8.0),
        (NSTextBlockLayer::Padding, NSRectEdge::MaxX, 8.0),
        (NSTextBlockLayer::Padding, NSRectEdge::MinY, pad(first)),
        (NSTextBlockLayer::Padding, NSRectEdge::MaxY, pad(last)),
        (NSTextBlockLayer::Margin, NSRectEdge::MinX, indent),
        (NSTextBlockLayer::Margin, NSRectEdge::MaxY, pad(last)),
    ] {
        block.setWidth_type_forLayer_edge(v, abs, layer, edge);
    }
    block
}

struct Md<'a, 'i> {
    out: Retained<NSMutableAttributedString>,
    dark: bool,
    width: f64,
    images: &'i mut ImageSource<'i>,
    footnotes: Vec<(&'a str, &'a [Block])>,
    /// Highlight runs per code block, keyed by its text's address and length.
    code: HashMap<(usize, usize), &'a [Run]>,
    /// Lines shown of any one code block (the pane shows only the top).
    block_lines: usize,
}

fn bullet(depth: usize) -> &'static str {
    ["•", "◦", "▪"][depth % 3]
}

/// Whether a link target may be clicked: AppKit hands a clicked link to NSWorkspace, which
/// would run a `file:` script, mount an `smb:` share or launch any registered scheme. Only web
/// and mail links are allowed.
fn safe_link(link: &str) -> bool {
    let Some((scheme, _)) = link.trim_start().split_once(':') else {
        return false;
    };
    ["http", "https", "mailto"]
        .iter()
        .any(|s| scheme.eq_ignore_ascii_case(s))
}

/// The `NSLinkAttributeName` value for a safe link target; `None` leaves the text unlinked.
fn link_value(link: &str) -> Option<Retained<AnyObject>> {
    if !safe_link(link) {
        return None;
    }
    let u = NSURL::URLWithString(&NSString::from_str(link.trim()))?;
    Some(u.into())
}

impl<'a> Md<'a, '_> {
    fn push(&self, s: &str, attrs: &AttrDict) {
        self.out.appendAttributedString(&attributed(s, attrs));
    }

    fn len(&self) -> usize {
        self.out.length()
    }

    fn color(&self, ctx: &Ctx) -> Retained<NSColor> {
        if ctx.secondary {
            NSColor::secondaryLabelColor()
        } else {
            NSColor::labelColor()
        }
    }

    fn base_attrs(&self, b: &Base) -> Retained<AttrDict> {
        Attrs::default()
            .set(
                key!(NSFontAttributeName),
                font(b.size, b.bold, false, false).into(),
            )
            .set(key!(NSForegroundColorAttributeName), b.color.clone().into())
            .set(key!(NSParagraphStyleAttributeName), b.style.clone().into())
            .dict()
    }

    fn blocks(&mut self, blocks: &'a [Block], ctx: &Ctx) {
        for b in blocks {
            self.block(b, ctx);
        }
    }

    fn block(&mut self, block: &'a Block, ctx: &Ctx) {
        match block {
            Block::Heading { level, content } => {
                let size = HEADING_PT[usize::from((*level).clamp(1, 6) - 1)];
                let style = Style {
                    before: if self.len() > 0 { 10.0 } else { 0.0 },
                    ..Style::indented(ctx.indent, 6.0)
                }
                .build();
                let b = Base {
                    size,
                    bold: true,
                    color: self.color(ctx),
                    style,
                };
                self.inlines(content, &b, self.width - ctx.indent);
                self.push("\n", &self.base_attrs(&b));
            }
            Block::Paragraph(inl) => self.paragraph(inl, ctx, None),
            Block::Code { text, .. } => self.code(text, ctx),
            Block::Quote(blocks) => {
                let inner = Ctx {
                    indent: ctx.indent + QUOTE_INDENT,
                    secondary: true,
                    ..ctx.clone()
                };
                self.blocks(blocks, &inner);
            }
            Block::List {
                ordered,
                start,
                items,
            } => {
                for (i, item) in items.iter().enumerate() {
                    let marker = match item.task {
                        Some(true) => "☑".to_string(),
                        Some(false) => "☐".to_string(),
                        None if *ordered => format!("{}.", start + i as u64),
                        None => bullet(ctx.depth).to_string(),
                    };
                    self.item(&item.blocks, marker, ctx);
                }
            }
            Block::Table {
                align,
                header,
                rows,
            } => self.table(align, header, rows, ctx),
            Block::Rule => self.rule(ctx),
            Block::Image { src, resolved, alt } => {
                let style = Style::indented(ctx.indent, 8.0).build();
                let b = Base {
                    size: ctx.size,
                    bold: false,
                    color: self.color(ctx),
                    style,
                };
                self.image(
                    resolved.as_deref(),
                    alt,
                    src,
                    None,
                    &b,
                    self.width - ctx.indent,
                );
                self.push("\n", &self.base_attrs(&b));
            }
            Block::FootnoteDef { label, blocks } => self.footnotes.push((label, blocks)),
        }
    }

    /// One list item (or footnote): `marker` and a tab before the first paragraph, the
    /// item's blocks indented under it.
    fn item(&mut self, blocks: &'a [Block], marker: String, ctx: &Ctx) {
        let inner = Ctx {
            indent: ctx.indent + LIST_INDENT,
            depth: ctx.depth + 1,
            ..ctx.clone()
        };
        let mut marker = Some((marker, ctx.indent));
        for b in blocks {
            match b {
                Block::Paragraph(inl) => self.paragraph(inl, &inner, marker.take()),
                other => {
                    if let Some(m) = marker.take() {
                        self.paragraph(&[], &inner, Some(m));
                    }
                    self.block(other, &inner);
                }
            }
        }
        if let Some(m) = marker {
            self.paragraph(&[], &inner, Some(m));
        }
    }

    /// `marker`: (text, indent it starts at) shown before the first line.
    fn paragraph(&mut self, inl: &[Inline], ctx: &Ctx, marker: Option<(String, f64)>) {
        let after = if ctx.depth > 0 { 3.0 } else { 8.0 };
        let mut style = Style::indented(ctx.indent, after);
        if let Some((_, at)) = &marker {
            style.first = *at;
            style.tab = Some(ctx.indent);
        }
        let b = Base {
            size: ctx.size,
            bold: false,
            color: self.color(ctx),
            style: style.build(),
        };
        let attrs = self.base_attrs(&b);
        if let Some((m, _)) = marker {
            self.push(&format!("{m}\t"), &attrs);
        }
        self.inlines(inl, &b, self.width - ctx.indent);
        self.push("\n", &attrs);
    }

    fn inlines(&mut self, inl: &[Inline], b: &Base, max_img: f64) {
        for i in inl {
            match i {
                Inline::Text {
                    s,
                    bold,
                    italic,
                    strike,
                    code,
                    link,
                } => {
                    let size = if *code { b.size - 1.0 } else { b.size };
                    let link = link.as_deref().and_then(link_value);
                    let color = if link.is_some() {
                        NSColor::linkColor()
                    } else {
                        b.color.clone()
                    };
                    let mut a = Attrs::default()
                        .set(
                            key!(NSFontAttributeName),
                            font(size, b.bold || *bold, *italic, *code).into(),
                        )
                        .set(key!(NSForegroundColorAttributeName), color.into())
                        .set(key!(NSParagraphStyleAttributeName), b.style.clone().into());
                    if *strike {
                        a = a.set(
                            key!(NSStrikethroughStyleAttributeName),
                            NSNumber::new_i32(1).into(),
                        );
                    }
                    if *code {
                        a = a.set(
                            key!(NSBackgroundColorAttributeName),
                            subtle_fill(self.dark).into(),
                        );
                    }
                    if let Some(l) = link {
                        a = a.set(key!(NSLinkAttributeName), l);
                    }
                    self.push(s, &a.dict());
                }
                Inline::FootnoteRef(label) => {
                    let size = (b.size * 0.75).round();
                    let a = Attrs::default()
                        .set(
                            key!(NSFontAttributeName),
                            font(size, false, false, false).into(),
                        )
                        .set(
                            key!(NSForegroundColorAttributeName),
                            NSColor::linkColor().into(),
                        )
                        .set(key!(NSParagraphStyleAttributeName), b.style.clone().into())
                        .set(
                            key!(NSBaselineOffsetAttributeName),
                            NSNumber::new_f64((b.size * 0.4).round()).into(),
                        );
                    self.push(label, &a.dict());
                }
                // Line separator: a new line inside the same paragraph.
                Inline::Break => self.push("\u{2028}", &self.base_attrs(b)),
                Inline::Image {
                    src,
                    resolved,
                    alt,
                    link,
                } => self.image(resolved.as_deref(), alt, src, link.as_deref(), b, max_img),
            }
        }
    }

    /// A local image as an attachment no wider than `max_w`, else its alt text.
    fn image(
        &mut self,
        resolved: Option<&Path>,
        alt: &str,
        src: &str,
        link: Option<&str>,
        b: &Base,
        max_w: f64,
    ) {
        let mut a = Attrs::default()
            .set(
                key!(NSFontAttributeName),
                font(b.size, b.bold, true, false).into(),
            )
            .set(key!(NSParagraphStyleAttributeName), b.style.clone().into());
        let link = link.and_then(link_value);
        if let Some(l) = &link {
            a = a.set(key!(NSLinkAttributeName), l.clone());
        }
        match resolved.and_then(|p| (self.images)(p)) {
            Some(p) => {
                let att = NSTextAttachment::new();
                att.setImage(Some(&p.image));
                let size = fit(p.size, max_w);
                att.setBounds(NSRect::new(NSPoint::new(0.0, 0.0), size));
                let s = NSMutableAttributedString::initWithAttributedString(
                    NSMutableAttributedString::alloc(),
                    &NSAttributedString::attributedStringWithAttachment(&att),
                );
                // SAFETY: font, paragraph style and link values for their keys; whole range.
                unsafe { s.addAttributes_range(&a.dict(), NSRange::new(0, s.length())) };
                self.out.appendAttributedString(&s);
            }
            None => {
                let text = if alt.is_empty() { src } else { alt };
                let color = if link.is_some() {
                    NSColor::linkColor()
                } else {
                    NSColor::secondaryLabelColor()
                };
                let a = a.set(key!(NSForegroundColorAttributeName), color.into());
                self.push(text, &a.dict());
            }
        }
    }

    /// A code block as consecutive `NSTextBlock` chunks of at most `CODE_CHUNK_LINES` lines with
    /// the same background: on layout TextKit fixes attributes across a whole block's range, so
    /// one huge block holding thousands of runs is slow. At most `block_lines` lines are shown.
    fn code(&mut self, text: &str, ctx: &Ctx) {
        let size = ctx.size - 1.0;
        let body = code_body(text);
        let runs = self.code.get(&code_key(text)).copied().unwrap_or(&[]);
        let mut lines: Vec<&str> = body.split_inclusive('\n').collect();
        if lines.is_empty() {
            lines.push("");
        }
        let hidden = lines.len().saturating_sub(self.block_lines);
        lines.truncate(self.block_lines.max(1));
        let chunks: Vec<&[&str]> = lines.chunks(CODE_CHUNK_LINES).collect();
        let font = font(size, false, false, true);
        let mut unit = 0;
        for (i, chunk) in chunks.iter().enumerate() {
            let last = i + 1 == chunks.len();
            let blocks = [code_block(self.dark, ctx.indent, i == 0, last)];
            let style = Style {
                blocks: &blocks,
                ..Style::indented(0.0, 0.0)
            }
            .build();
            let attrs = |color: Retained<NSColor>| {
                Attrs::default()
                    .set(key!(NSFontAttributeName), font.clone().into())
                    .set(key!(NSForegroundColorAttributeName), color.into())
                    .set(key!(NSParagraphStyleAttributeName), style.clone().into())
                    .dict()
            };
            let mut chunk_text = chunk.concat();
            let end = unit + utf16_len(&chunk_text);
            // Runs overlapping this chunk, clipped and made relative to it.
            let first_run = runs.partition_point(|r| r.start + r.len <= unit);
            let local: Vec<Run> = runs[first_run..]
                .iter()
                .take_while(|r| r.start < end)
                .map(|r| {
                    let start = r.start.max(unit);
                    Run {
                        start: start - unit,
                        len: (r.start + r.len).min(end) - start,
                        ..r.clone()
                    }
                })
                .collect();
            if !chunk_text.ends_with('\n') {
                chunk_text.push('\n');
            }
            let s = styled(&chunk_text, &attrs(NSColor::textColor()), &local, size);
            self.out.appendAttributedString(&s);
            if last && hidden > 0 {
                let more = format!("… {} more lines\n", thousands(hidden));
                self.push(&more, &attrs(NSColor::secondaryLabelColor()));
            }
            unit = end;
        }
    }

    fn table(
        &mut self,
        align: &[Align],
        header: &[Vec<Inline>],
        rows: &[Vec<Vec<Inline>>],
        ctx: &Ctx,
    ) {
        let cols = align.len().max(header.len()).max(1);
        let table = NSTextTable::new();
        table.setNumberOfColumns(cols);
        table.setCollapsesBorders(true);
        table.setContentWidth_type(100.0, NSTextBlockValueType::PercentageValueType);
        table.setWidth_type_forLayer_edge(
            ctx.indent,
            NSTextBlockValueType::AbsoluteValueType,
            NSTextBlockLayer::Margin,
            NSRectEdge::MinX,
        );
        table.setWidth_type_forLayer_edge(
            8.0,
            NSTextBlockValueType::AbsoluteValueType,
            NSTextBlockLayer::Margin,
            NSRectEdge::MaxY,
        );
        let max_img = (self.width - ctx.indent) / cols as f64 - 10.0;
        let empty: Vec<Inline> = Vec::new();
        for (r, row) in std::iter::once(header)
            .chain(rows.iter().map(Vec::as_slice))
            .enumerate()
        {
            for c in 0..cols {
                let cell =
                    NSTextTableBlock::initWithTable_startingRow_rowSpan_startingColumn_columnSpan(
                        NSTextTableBlock::alloc(),
                        &table,
                        r as isize,
                        1,
                        c as isize,
                        1,
                    );
                cell.setWidth_type_forLayer(
                    0.5,
                    NSTextBlockValueType::AbsoluteValueType,
                    NSTextBlockLayer::Border,
                );
                cell.setBorderColor(Some(&NSColor::separatorColor()));
                cell.setWidth_type_forLayer(
                    5.0,
                    NSTextBlockValueType::AbsoluteValueType,
                    NSTextBlockLayer::Padding,
                );
                if r == 0 {
                    cell.setBackgroundColor(Some(&subtle_fill(self.dark)));
                }
                let blocks = [Retained::into_super(cell)];
                let style = Style {
                    align: match align.get(c) {
                        Some(Align::Left) => NSTextAlignment::Left,
                        Some(Align::Center) => NSTextAlignment::Center,
                        Some(Align::Right) => NSTextAlignment::Right,
                        _ => NSTextAlignment::Natural,
                    },
                    blocks: &blocks,
                    ..Style::indented(0.0, 0.0)
                }
                .build();
                let b = Base {
                    size: ctx.size,
                    bold: r == 0,
                    color: self.color(ctx),
                    style,
                };
                // Rows may be shorter than the header; missing cells stay empty.
                let content = row.get(c).unwrap_or(&empty);
                self.inlines(content, &b, max_img);
                self.push("\n", &self.base_attrs(&b));
            }
        }
    }

    fn rule(&mut self, ctx: &Ctx) {
        let block = NSTextBlock::new();
        // Without a width a block shrinks to its narrowest content.
        block.setContentWidth_type(100.0, NSTextBlockValueType::PercentageValueType);
        block.setWidth_type_forLayer_edge(
            1.0,
            NSTextBlockValueType::AbsoluteValueType,
            NSTextBlockLayer::Border,
            NSRectEdge::MaxY,
        );
        block.setBorderColor(Some(&NSColor::separatorColor()));
        for (edge, v) in [
            (NSRectEdge::MinX, ctx.indent),
            (NSRectEdge::MinY, 6.0),
            (NSRectEdge::MaxY, 10.0),
        ] {
            block.setWidth_type_forLayer_edge(
                v,
                NSTextBlockValueType::AbsoluteValueType,
                NSTextBlockLayer::Margin,
                edge,
            );
        }
        let blocks = [block];
        let style = Style {
            blocks: &blocks,
            ..Style::indented(0.0, 0.0)
        }
        .build();
        let attrs = Attrs::default()
            .set(
                key!(NSFontAttributeName),
                font(2.0, false, false, false).into(),
            )
            .set(key!(NSParagraphStyleAttributeName), style.into())
            .dict();
        // An empty paragraph draws no block; a no-break space gives the border a line.
        self.push("\u{a0}\n", &attrs);
    }

    /// Footnote definitions, after a rule at the end of the document.
    fn footnotes(&mut self) {
        let notes = std::mem::take(&mut self.footnotes);
        if notes.is_empty() {
            return;
        }
        let ctx = Ctx {
            indent: 0.0,
            secondary: false,
            size: FOOTNOTE_PT,
            depth: 0,
        };
        self.rule(&ctx);
        for (label, blocks) in notes {
            self.item(blocks, format!("{label}."), &ctx);
        }
    }
}

/// Build the Markdown string. `images` supplies decoded local images, `width` is the text width
/// images are fitted to, `code` holds the runs of each code block in `code_blocks` order and
/// `block_lines` caps the lines shown per code block.
fn markdown_string(
    blocks: &[Block],
    dark: bool,
    width: f64,
    images: &mut ImageSource<'_>,
    code: &[Vec<Run>],
    block_lines: usize,
) -> Retained<NSAttributedString> {
    let mut bodies = Vec::new();
    code_blocks(blocks, &mut bodies);
    let code = bodies
        .iter()
        .zip(code)
        .map(|((_, text), runs)| (code_key(text), runs.as_slice()))
        .collect();
    let mut md = Md {
        out: NSMutableAttributedString::new(),
        dark,
        width,
        images,
        footnotes: Vec::new(),
        code,
        block_lines,
    };
    md.out.beginEditing();
    let ctx = Ctx {
        indent: 0.0,
        secondary: false,
        size: BODY_PT,
        depth: 0,
    };
    md.blocks(blocks, &ctx);
    md.footnotes();
    md.out.endEditing();
    Retained::into_super(md.out)
}

/// Identity of a code block's text (it does not move between collecting and rendering).
fn code_key(text: &str) -> (usize, usize) {
    (text.as_ptr() as usize, text.len())
}

fn code_body(text: &str) -> &str {
    text.strip_suffix('\n').unwrap_or(text)
}

/// Every fenced or indented code block (language, text), depth first.
fn code_blocks<'b>(blocks: &'b [Block], out: &mut Vec<(Option<&'b str>, &'b str)>) {
    for b in blocks {
        match b {
            Block::Code { lang, text } => out.push((lang.as_deref(), text)),
            Block::Quote(bs) | Block::FootnoteDef { blocks: bs, .. } => code_blocks(bs, out),
            Block::List { items, .. } => {
                for ListItem { blocks, .. } in items {
                    code_blocks(blocks, out);
                }
            }
            _ => {}
        }
    }
}

/// Highlight runs for each code block (in `code_blocks` order): at most `block_lines` lines of
/// each block (what is shown) and `budget` lines in all.
fn highlight_code(
    blocks: &[Block],
    dark: bool,
    budget: usize,
    block_lines: usize,
    cancel: &Cancel,
) -> Vec<Vec<Run>> {
    let theme = if dark { Theme::Dark } else { Theme::Light };
    let mut left = budget;
    let mut bodies = Vec::new();
    code_blocks(blocks, &mut bodies);
    bodies
        .into_iter()
        .map(|(lang, text)| {
            let body = code_body(text);
            let lines = line_count(body).min(left).min(block_lines);
            match lang {
                Some(lang) if lines > 0 => {
                    left -= lines;
                    utf16_runs(body, &highlight(body, lang, theme, lines, cancel))
                }
                _ => Vec::new(),
            }
        })
        .collect()
}

/// Loads local images on the calling thread, within `cap` images and `budget` bitmap bytes.
fn image_loader(width: f64, cap: usize, budget: usize) -> impl FnMut(&Path) -> Option<Pic> {
    let mut images = ImageBudget::new(cap, budget);
    move |p: &Path| {
        let d = images.decode(p, width * SCALE)?;
        Some(pic(&d.image, d.size))
    }
}

/// Styled Markdown: headings (24/20/17/15/13/13 pt bold), 13 pt paragraphs, inline
/// bold/italic/strike/code/links, lists and task lists, quotes, highlighted code blocks, tables
/// (`NSTextTable`), rules, local images (fitted to the text width) and footnotes at the end.
/// Code highlighting and image decoding happen on the calling thread.
pub fn attributed_markdown(
    blocks: &[Block],
    dark: bool,
    _mtm: MainThreadMarker,
) -> Retained<NSAttributedString> {
    let mut load = image_loader(DEFAULT_TEXT_WIDTH, VIEWER_IMAGES, VIEWER_IMAGE_BYTES);
    let never: Cancel = Arc::new(AtomicBool::new(false));
    let code = highlight_code(blocks, dark, VIEWER_CODE_LINES, usize::MAX, &never);
    markdown_string(
        blocks,
        dark,
        DEFAULT_TEXT_WIDTH,
        &mut load,
        &code,
        usize::MAX,
    )
}

/// Text width inside a scroll view `w` points wide.
fn text_width(w: f64) -> f64 {
    (w - 2.0 * INSET - 16.0).max(100.0)
}

fn image_paths<'b>(blocks: &'b [Block], out: &mut Vec<&'b Path>) {
    fn inl<'b>(v: &'b [Inline], out: &mut Vec<&'b Path>) {
        for i in v {
            if let Inline::Image {
                resolved: Some(p), ..
            } = i
            {
                out.push(p);
            }
        }
    }
    for b in blocks {
        match b {
            Block::Heading { content, .. } | Block::Paragraph(content) => inl(content, out),
            Block::Image {
                resolved: Some(p), ..
            } => out.push(p),
            Block::Quote(bs) | Block::FootnoteDef { blocks: bs, .. } => image_paths(bs, out),
            Block::List { items, .. } => {
                for ListItem { blocks, .. } in items {
                    image_paths(blocks, out);
                }
            }
            Block::Table { header, rows, .. } => {
                for c in header.iter().chain(rows.iter().flatten()) {
                    inl(c, out);
                }
            }
            _ => {}
        }
    }
}

/// A local image decoded off the main thread.
struct Decoded {
    image: CFRetained<CGImage>,
    size: NSSize,
}

/// Decodes images until `cap` images or `budget` bitmap bytes are used up.
struct ImageBudget {
    cap: usize,
    budget: usize,
    count: usize,
    used: usize,
}

impl ImageBudget {
    fn new(cap: usize, budget: usize) -> Self {
        ImageBudget {
            cap,
            budget,
            count: 0,
            used: 0,
        }
    }

    fn decode(&mut self, path: &Path, max_px: f64) -> Option<Decoded> {
        if self.count >= self.cap || self.used >= self.budget {
            return None;
        }
        // decode_file checks the estimated size first, so an image that cannot fit is never
        // decoded; the actual bitmap size is what gets counted.
        let (image, size) = decode_file(path, max_px, self.budget - self.used)?;
        let bytes = CGImage::bytes_per_row(Some(&image)) * CGImage::height(Some(&image));
        if self.used + bytes > self.budget {
            return None;
        }
        self.count += 1;
        self.used += bytes;
        Some(Decoded { image, size })
    }
}

fn limits_for_images(p: Purpose) -> (usize, usize) {
    match p {
        Purpose::Pane => (PANE_IMAGES, PANE_IMAGE_BYTES),
        Purpose::Viewer => (VIEWER_IMAGES, VIEWER_IMAGE_BYTES),
    }
}

/// A parsed Markdown document with everything the main thread needs: decoded images and
/// code-block highlight runs.
pub(crate) struct MdDoc {
    blocks: Vec<Block>,
    images: HashMap<PathBuf, Decoded>,
    code: Vec<Vec<Run>>,
    dark: bool,
    width: f64,
    /// Lines shown per code block.
    block_lines: usize,
}

impl MdDoc {
    /// Parse `text` (relative images against `base`) for a view `width` points wide.
    /// Runs off the main thread.
    pub(crate) fn prepare(
        text: &str,
        base: &Path,
        purpose: Purpose,
        dark: bool,
        width: f64,
        cancel: &Cancel,
    ) -> Result<Self, Error> {
        let blocks = preview::markdown::markdown(text, base);
        check(cancel)?;
        let width = text_width(width);
        let (cap, budget) = limits_for_images(purpose);
        let mut decoder = ImageBudget::new(cap, budget);
        let mut paths = Vec::new();
        image_paths(&blocks, &mut paths);
        let mut images = HashMap::new();
        let read_cloud = limits(purpose).read_cloud;
        for p in paths {
            check(cancel)?;
            // Decoding a cloud-only image would download it: the pane shows its alt text.
            if !read_cloud && std::fs::metadata(p).is_ok_and(|m| preview::is_dataless(p, &m)) {
                continue;
            }
            if !images.contains_key(p)
                && let Some(d) = decoder.decode(p, width * SCALE)
            {
                images.insert(p.to_path_buf(), d);
            }
        }
        let (lines, block_lines) = match purpose {
            Purpose::Pane => (PANE_CODE_LINES, PANE_CODE_BLOCK_LINES),
            Purpose::Viewer => (VIEWER_CODE_LINES, usize::MAX),
        };
        let code = highlight_code(&blocks, dark, lines, block_lines, cancel);
        check(cancel)?;
        Ok(MdDoc {
            blocks,
            images,
            code,
            dark,
            width,
            block_lines,
        })
    }

    fn attributed(&self) -> Retained<NSAttributedString> {
        let images = &self.images;
        let mut load = |p: &Path| images.get(p).map(|d| pic(&d.image, d.size));
        markdown_string(
            &self.blocks,
            self.dark,
            self.width,
            &mut load,
            &self.code,
            self.block_lines,
        )
    }
}

/// The Office "Reading" view, prepared off the main thread: rendered Markdown, or highlighted
/// Markdown source when the text is too large to render.
pub(crate) enum Reading {
    Doc(MdDoc),
    Source { text: String, runs: Vec<Run> },
}

impl Reading {
    pub(crate) fn prepare(
        text: String,
        base: &Path,
        dark: bool,
        width: f64,
        cancel: &Cancel,
    ) -> Result<Self, Error> {
        if text.len() <= MARKDOWN_RENDER_MAX {
            return MdDoc::prepare(&text, base, Purpose::Viewer, dark, width, cancel)
                .map(Reading::Doc);
        }
        let theme = if dark { Theme::Dark } else { Theme::Light };
        let spans = highlight(&text, "md", theme, LARGE_HIGHLIGHT_LINES, cancel);
        check(cancel)?;
        let runs = utf16_runs(&text, &spans);
        Ok(Reading::Source { text, runs })
    }
}

/// Office "Reading" view: read-only, with the find bar. `None` gives an empty view.
pub(crate) fn reading_scroll(
    reading: Option<Reading>,
    size: (f64, f64),
    mtm: MainThreadMarker,
) -> Retained<NSScrollView> {
    let s = match reading {
        Some(Reading::Doc(doc)) => doc.attributed(),
        Some(Reading::Source { text, runs }) => code_string(&text, &runs),
        None => NSAttributedString::new(),
    };
    text_scroll(&s, size, true, None, mtm)
}

struct MarkdownView {
    doc: MdDoc,
    facts: Facts,
    size: (f64, f64),
    viewer: bool,
}

impl Prepared for MarkdownView {
    fn facts(&self) -> Facts {
        self.facts.clone()
    }
    fn into_view(self: Box<Self>, mtm: MainThreadMarker) -> Retained<NSView> {
        let s = self.doc.attributed();
        Retained::into_super(text_scroll(&s, self.size, self.viewer, None, mtm))
    }
}

/// GFM Markdown rendered natively (no WebKit).
pub struct Markdown;

impl Renderer for Markdown {
    fn name(&self) -> &'static str {
        "markdown"
    }
    fn supports(&self, kind: &Kind, _: Purpose) -> bool {
        matches!(kind, Kind::Markdown)
    }
    fn prepare(&self, req: &Request, cancel: &Cancel) -> Result<Box<dyn Prepared>, Error> {
        check(cancel)?;
        let limit = limits(req.purpose).markdown_bytes;
        let loaded = match load(&req.path, limit, cancel) {
            Err(Error::Unsupported) => return to_quicklook(req, cancel),
            r => r?,
        };
        if loaded.text.len() > MARKDOWN_RENDER_MAX {
            let extra = vec![("Shown as".to_string(), "Source (large file)".to_string())];
            return prepare_code(req, loaded, Some("md"), extra, cancel);
        }
        let base = req.path.parent().unwrap_or(Path::new("/"));
        let doc = MdDoc::prepare(
            &loaded.text,
            base,
            req.purpose,
            req.dark,
            req.size.0,
            cancel,
        )?;
        let mut facts = vec![
            ("Encoding".to_string(), loaded.encoding),
            ("Lines".to_string(), thousands(line_count(&loaded.text))),
        ];
        if loaded.truncated {
            facts.push(("Shown".into(), format!("First {}", size_label(limit))));
        }
        Ok(Box::new(MarkdownView {
            doc,
            facts: Facts(facts),
            size: req.size,
            viewer: req.purpose == Purpose::Viewer,
        }))
    }
}
