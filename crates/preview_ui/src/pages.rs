//! Paged views of Word (.docx) and PowerPoint (.pptx) files: the models from
//! `preview::office::{doc, deck}` drawn into an in-memory vector PDF, one page per page or
//! slide, shown in the same PDFKit view as a PDF (thumbnails, fit to width, zoom, find).
//!
//! Word: an attributed string (styles, list markers, `NSTextTable` tables, image attachments,
//! page breaks as U+000C) paginated with TextKit 1 into one `NSTextContainer` per page, headers
//! and footers drawn per page. PowerPoint: CoreGraphics shapes and pictures, text through
//! `NSStringDrawing`.
//!
//! Each file is rendered on a thread of its own, so the TextKit objects stay on one thread and
//! the 512 KB GCD stacks are not used for layout. The first page is handed to `prepare`
//! straight away; the viewer's remaining pages follow in chunks, posted to the main thread and
//! inserted into the shown document (`insertPage:atIndex:`) without blocking it. A job stops at
//! `MAX_PAGES`, after `JOB_TIME`, when its request is cancelled, or once its view is gone.

use crate::apple::{bridged, decode, number, ns_image};
use objc2::rc::{Retained, Weak};
use objc2::runtime::AnyObject;
use objc2::AnyThread;
use objc2_app_kit::{
    NSAttributedStringAttachmentConveniences,
    NSAttributedStringNSExtendedStringDrawing, NSColor, NSFont, NSFontDescriptorSymbolicTraits,
    NSGraphicsContext, NSImage, NSLayoutManager, NSLineBreakMode, NSMutableParagraphStyle,
    NSParagraphStyle, NSStringDrawingOptions, NSTextAlignment, NSTextAttachment, NSTextBlock,
    NSTextBlockDimension, NSTextBlockLayer, NSTextBlockValueType, NSTextContainer, NSTextStorage,
    NSTextTab, NSTextTable, NSTextTableBlock, NSTextTableLayoutAlgorithm,
};
use objc2_core_foundation::{
    CFData, CFMutableData, CFRetained, CGAffineTransform, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapContextCreateImage, CGColorSpace, CGContext, CGDataConsumer,
    CGImage, CGImageAlphaInfo, CGInterpolationQuality, CGPDFContextBeginPage, CGPDFContextClose,
    CGPDFContextCreate, CGPDFContextEndPage,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSAttributedStringKey, NSData, NSDictionary,
    NSMutableAttributedString, NSNumber, NSPoint, NSRange, NSRect, NSRectEdge, NSSize, NSString,
};
use objc2_image_io::CGImageSource;
use objc2_pdf_kit::{PDFDocument, PDFThumbnailView, PDFView};
use preview::office::deck::{self, Deck, Geom, ItemKind, PathCmd, Rgba, Slide};
use preview::office::doc::{self, Block, Document, Inline, LineSpacing, Paragraph, Table};
use preview::{Cancel, Error};
use std::cell::RefCell;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Pages (or slides) rendered at most.
pub const MAX_PAGES: usize = 2_000;
/// A job stops after this long, whatever is left.
const JOB_TIME: Duration = Duration::from_secs(60);
/// How long `prepare` waits for the first page before giving up on this renderer.
const FIRST_TIMEOUT: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(40);
/// Later pages are posted to the main thread in chunks of about this much work.
const CHUNK_TIME: Duration = Duration::from_millis(150);
/// Embedded images are decoded at most this many pixels on the longest side…
const VIEWER_IMAGE_PX: f64 = 2048.0;
const PANE_IMAGE_PX: f64 = 1024.0;
/// …only from sources of at most this many pixels…
const MAX_SOURCE_PIXELS: f64 = 100.0e6;
/// …and within these decoded bytes per document.
const VIEWER_IMAGE_BYTES: usize = 256 << 20;
const PANE_IMAGE_BYTES: usize = 32 << 20;
/// Consecutive pages TextKit fills with nothing before pagination gives up (an element taller
/// than a page).
const MAX_EMPTY_PAGES: usize = 3;
macro_rules! key {
    ($k:ident) => {
        // SAFETY: reading one of AppKit's immutable attribute-name constants.
        unsafe { objc2_app_kit::$k }
    };
}

type AttrDict = NSDictionary<NSAttributedStringKey, AnyObject>;

/// Which paged format a file is, by extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Word,
    Slides,
}

pub fn format_of(path: &Path) -> Option<Format> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "docx" | "docm" | "dotx" | "dotm" => Some(Format::Word),
        "pptx" | "pptm" | "ppsx" | "ppsm" | "potx" | "potm" => Some(Format::Slides),
        _ => None,
    }
}

// ---- shared drawing helpers ----

/// The macOS stand-in for an Office font that is not installed.
fn substitute(face: &str) -> &str {
    match face {
        "" | "Calibri" | "Aptos" | "Segoe UI" | "Carlito" | "Liberation Sans" | "Arial Nova" => {
            "Helvetica Neue"
        }
        "Calibri Light" | "Aptos Light" | "Aptos Display" | "Segoe UI Light" | "Segoe UI Semilight" => {
            "HelveticaNeue-Light"
        }
        "Cambria" | "Cambria Math" | "Caladea" => "Georgia",
        "Consolas" | "Lucida Console" | "Cascadia Code" | "Cascadia Mono" => "Menlo",
        "Century Gothic" => "Avenir Next",
        f => f,
    }
}

/// Face, size (bits), bold, italic.
type FontKey = (String, u64, bool, bool);
/// An image attachment and its pixel size.
type Pic = (Retained<NSImage>, f64, f64);

#[derive(Default)]
struct Fonts {
    /// Few faces and sizes per document: a list is enough.
    cache: Vec<(FontKey, Retained<NSFont>)>,
}

impl Fonts {
    fn get(&mut self, face: &str, size: f64, bold: bool, italic: bool) -> Retained<NSFont> {
        let size = if size.is_finite() { size.clamp(1.0, 4000.0) } else { 12.0 };
        let k = (face.to_string(), size.to_bits(), bold, italic);
        if let Some((_, f)) = self.cache.iter().find(|(c, _)| *c == k) {
            return f.clone();
        }
        let name = substitute(face);
        let base = NSFont::fontWithName_size(&NSString::from_str(name), size)
            .or_else(|| NSFont::fontWithName_size(&NSString::from_str("Helvetica Neue"), size))
            .unwrap_or_else(|| NSFont::systemFontOfSize(size));
        let mut traits = NSFontDescriptorSymbolicTraits::empty();
        if bold {
            traits |= NSFontDescriptorSymbolicTraits::TraitBold;
        }
        if italic {
            traits |= NSFontDescriptorSymbolicTraits::TraitItalic;
        }
        let f = if traits.is_empty() {
            base
        } else {
            let d = base.fontDescriptor();
            let d = d.fontDescriptorWithSymbolicTraits(d.symbolicTraits() | traits);
            NSFont::fontWithDescriptor_size(&d, size).unwrap_or(base)
        };
        self.cache.push((k, f.clone()));
        f
    }
}

fn rgb(c: [u8; 3]) -> Retained<NSColor> {
    let f = |v: u8| f64::from(v) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(f(c[0]), f(c[1]), f(c[2]), 1.0)
}

fn rgba(c: Rgba) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(c[0], c[1], c[2], c[3])
}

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

fn append(out: &NSMutableAttributedString, s: &str, attrs: &AttrDict) {
    // SAFETY: every value matches its key (fonts, colours, numbers, paragraph styles).
    let a = unsafe {
        NSAttributedString::initWithString_attributes(
            NSAttributedString::alloc(),
            &NSString::from_str(s),
            Some(attrs),
        )
    };
    out.appendAttributedString(&a);
}

fn tab_stop(at: f64) -> Retained<NSArray<NSTextTab>> {
    // SAFETY: empty options dictionary.
    let tab = unsafe {
        NSTextTab::initWithTextAlignment_location_options(
            NSTextTab::alloc(),
            NSTextAlignment::Natural,
            at.max(0.0),
            &NSDictionary::new(),
        )
    };
    NSArray::from_retained_slice(&[tab])
}

fn align(a: doc::Align) -> NSTextAlignment {
    match a {
        doc::Align::Left => NSTextAlignment::Left,
        doc::Align::Center => NSTextAlignment::Center,
        doc::Align::Right => NSTextAlignment::Right,
        doc::Align::Justify => NSTextAlignment::Justified,
    }
}

/// Embedded image bytes decoded within a pixel cap per image and a byte budget per document.
struct Decoder {
    max_px: f64,
    left: usize,
}

impl Decoder {
    fn new(pane: bool) -> Self {
        if pane {
            Decoder {
                max_px: PANE_IMAGE_PX,
                left: PANE_IMAGE_BYTES,
            }
        } else {
            Decoder {
                max_px: VIEWER_IMAGE_PX,
                left: VIEWER_IMAGE_BYTES,
            }
        }
    }

    /// The image, or None when it is unreadable, its source is over `MAX_SOURCE_PIXELS` or its
    /// decode would pass the budget (all checked before decoding).
    fn decode(&mut self, data: &[u8]) -> Option<CFRetained<CGImage>> {
        let cf = CFData::from_bytes(data);
        // SAFETY: valid data, no options.
        let src = unsafe { CGImageSource::with_data(&cf, None) }?;
        // SAFETY: valid source and index.
        let props = unsafe { src.properties_at_index(0, None) }?;
        let props = bridged(&props);
        let (w, h) = (number(props, "PixelWidth")?, number(props, "PixelHeight")?);
        if !(w >= 1.0 && h >= 1.0) || w * h > MAX_SOURCE_PIXELS {
            return None;
        }
        let long = w.max(h);
        let scale = (self.max_px / long).min(1.0);
        let bytes = ((w * scale).ceil() * (h * scale).ceil() * 4.0) as usize;
        if bytes > self.left {
            return None;
        }
        let img = decode(&src, self.max_px.min(long))?;
        self.left -= bytes;
        Some(img)
    }
}

/// A PDF being written to memory.
struct PdfOut {
    data: CFRetained<CFMutableData>,
    ctx: CFRetained<CGContext>,
    pages: usize,
}

impl PdfOut {
    fn new(w: f64, h: f64) -> Option<Self> {
        let data = CFMutableData::new(None, 0)?;
        let consumer = CGDataConsumer::with_cf_data(Some(&data))?;
        let media = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w, h));
        // SAFETY: valid consumer and media box; no auxiliary info.
        let ctx = unsafe { CGPDFContextCreate(Some(&consumer), &media, None) }?;
        Some(PdfOut {
            data,
            ctx,
            pages: 0,
        })
    }

    fn page(&mut self, draw: impl FnOnce(&CGContext)) {
        // SAFETY: a PDF context; no page info.
        unsafe { CGPDFContextBeginPage(Some(&self.ctx), None) };
        objc2::rc::autoreleasepool(|_| draw(&self.ctx));
        CGPDFContextEndPage(Some(&self.ctx));
        self.pages += 1;
    }

    fn finish(self) -> Vec<u8> {
        CGPDFContextClose(Some(&self.ctx));
        drop(self.ctx);
        self.data.to_vec()
    }
}

/// A page `size` (points) drawn `width_px` wide on white; very tall pages are cut at 4:1.
fn raster(size: (f64, f64), width_px: f64, draw: impl FnOnce(&CGContext)) -> Option<CFRetained<CGImage>> {
    let w = width_px.clamp(16.0, 4096.0).round();
    let h = (w * size.1 / size.0).min(w * 4.0).max(1.0).round();
    let cs = CGColorSpace::new_device_rgb()?;
    // SAFETY: CoreGraphics allocates the buffer; 8-bit premultiplied RGBA is supported.
    let ctx = unsafe {
        CGBitmapContextCreate(
            std::ptr::null_mut(),
            w as usize,
            h as usize,
            8,
            0,
            Some(&cs),
            CGImageAlphaInfo::PremultipliedLast.0,
        )
    }?;
    CGContext::set_rgb_fill_color(Some(&ctx), 1.0, 1.0, 1.0, 1.0);
    CGContext::fill_rect(Some(&ctx), CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w, h)));
    let scale = w / size.0;
    CGContext::scale_ctm(Some(&ctx), scale, scale);
    // Anchor the page's top at the bitmap's top.
    CGContext::translate_ctm(Some(&ctx), 0.0, h / scale - size.1);
    objc2::rc::autoreleasepool(|_| draw(&ctx));
    CGBitmapContextCreateImage(Some(&ctx))
}

/// Draw with a top-left origin (y down) and AppKit's current context set to `ctx`, flipped.
fn flipped(ctx: &CGContext, height: f64, draw: impl FnOnce()) {
    CGContext::save_g_state(Some(ctx));
    CGContext::translate_ctm(Some(ctx), 0.0, height);
    CGContext::scale_ctm(Some(ctx), 1.0, -1.0);
    let ns = NSGraphicsContext::graphicsContextWithCGContext_flipped(ctx, true);
    let prev = NSGraphicsContext::currentContext();
    NSGraphicsContext::setCurrentContext(Some(&ns));
    draw();
    NSGraphicsContext::setCurrentContext(prev.as_deref());
    CGContext::restore_g_state(Some(ctx));
}

// ---- Word ----

/// Attributed string for a Word model.
struct WordText<'d> {
    doc: &'d Document,
    fonts: Fonts,
    /// By run style index.
    attrs: Vec<Option<Retained<AttrDict>>>,
    /// By image index: not yet decoded, or the decoded image (None when unreadable).
    images: Vec<Option<Option<Pic>>>,
    decoder: Decoder,
    body: (f64, f64),
    /// Building a header or footer: no page breaks, and PAGE fields become a one-character
    /// placeholder whose position is recorded in `marks`.
    in_band: bool,
    marks: Vec<usize>,
}

/// A header or footer, built once: its text with placeholders where page numbers go.
struct Band {
    text: Retained<NSMutableAttributedString>,
    marks: Vec<usize>,
}

impl Band {
    /// The band for page `n` (1-based): shared when it shows no page number.
    fn for_page(&self, n: usize) -> Retained<NSMutableAttributedString> {
        if self.marks.is_empty() {
            return self.text.clone();
        }
        let s = NSMutableAttributedString::initWithAttributedString(
            NSMutableAttributedString::alloc(),
            &self.text,
        );
        let num = NSString::from_str(&n.to_string());
        // From the end, so earlier positions stay valid.
        for &at in self.marks.iter().rev() {
            s.replaceCharactersInRange_withString(NSRange::new(at, 1), &num);
        }
        s
    }
}

impl<'d> WordText<'d> {
    fn new(doc: &'d Document, pane: bool) -> Self {
        let p = &doc.page;
        WordText {
            doc,
            fonts: Fonts::default(),
            attrs: Vec::new(),
            images: Vec::new(),
            decoder: Decoder::new(pane),
            body: (
                (p.width - p.left - p.right).max(36.0),
                (p.height - p.top - p.bottom).max(36.0),
            ),
            in_band: false,
            marks: Vec::new(),
        }
    }

    fn attrs(&mut self, style: u32) -> Retained<AttrDict> {
        if let Some(Some(a)) = self.attrs.get(style as usize) {
            return a.clone();
        }
        let Some(s) = self.doc.styles.get(style as usize).or(self.doc.styles.first()) else {
            let a = Attrs::default()
                .set(key!(NSFontAttributeName), self.fonts.get("", 11.0, false, false).into())
                .dict();
            return a;
        };
        let small = s.vert != doc::Vert::Baseline;
        let size = if small { s.points() * 0.65 } else { s.points() };
        let mut a = Attrs::default()
            .set(key!(NSFontAttributeName), self.fonts.get(&s.font, size, s.bold, s.italic).into())
            .set(
                key!(NSForegroundColorAttributeName),
                s.color.map_or_else(NSColor::blackColor, rgb).into(),
            );
        if s.underline {
            a = a.set(key!(NSUnderlineStyleAttributeName), NSNumber::new_isize(1).into());
        }
        if s.strike {
            a = a.set(key!(NSStrikethroughStyleAttributeName), NSNumber::new_isize(1).into());
        }
        if let Some(h) = s.highlight {
            a = a.set(key!(NSBackgroundColorAttributeName), rgb(h).into());
        }
        match s.vert {
            doc::Vert::Super => a = a.set(key!(NSBaselineOffsetAttributeName), NSNumber::new_f64(s.points() * 0.35).into()),
            doc::Vert::Sub => a = a.set(key!(NSBaselineOffsetAttributeName), NSNumber::new_f64(-s.points() * 0.15).into()),
            doc::Vert::Baseline => {}
        }
        let d = a.dict();
        let i = style as usize;
        if i < self.doc.styles.len() {
            if self.attrs.len() <= i {
                self.attrs.resize(i + 1, None);
            }
            if let Some(slot) = self.attrs.get_mut(i) {
                *slot = Some(d.clone());
            }
        }
        d
    }

    fn image(&mut self, i: usize) -> Option<Pic> {
        if let Some(Some(v)) = self.images.get(i) {
            return v.clone();
        }
        let v = self
            .doc
            .images
            .get(i)
            .and_then(|b| b.as_deref())
            .and_then(|b| self.decoder.decode(b))
            .map(|cg| {
                let (w, h) = (CGImage::width(Some(&cg)) as f64, CGImage::height(Some(&cg)) as f64);
                (ns_image(&cg, Some(NSSize::new(w, h))), w, h)
            });
        if i < self.doc.images.len() {
            if self.images.len() <= i {
                self.images.resize(i + 1, None);
            }
            if let Some(slot) = self.images.get_mut(i) {
                *slot = Some(v.clone());
            }
        }
        v
    }

    fn style(&self, p: &Paragraph, blocks: &[Retained<NSTextBlock>]) -> Retained<NSParagraphStyle> {
        let s = &p.style;
        let ps = NSMutableParagraphStyle::new();
        let left = s.left.max(0.0);
        ps.setHeadIndent(left);
        ps.setFirstLineHeadIndent((left + s.first_line).max(0.0));
        ps.setTailIndent(-s.right.max(0.0));
        ps.setParagraphSpacingBefore(s.before);
        ps.setParagraphSpacing(s.after);
        ps.setAlignment(align(s.align));
        ps.setDefaultTabInterval(36.0);
        match s.line {
            LineSpacing::Multiple(m) => ps.setLineHeightMultiple(m),
            LineSpacing::Exact(v) => {
                ps.setMinimumLineHeight(v);
                ps.setMaximumLineHeight(v);
            }
            LineSpacing::AtLeast(v) => ps.setMinimumLineHeight(v),
        }
        if p.marker.is_some() {
            ps.setTabStops(Some(&tab_stop(left)));
        }
        let mut all: Vec<Retained<NSTextBlock>> = blocks.to_vec();
        if let Some(sh) = s.shading {
            let b = NSTextBlock::new();
            b.setContentWidth_type(100.0, NSTextBlockValueType::PercentageValueType);
            b.setBackgroundColor(Some(&rgb(sh)));
            all.push(b);
        }
        if !all.is_empty() {
            ps.setTextBlocks(&NSArray::from_retained_slice(&all));
        }
        Retained::into_super(ps)
    }

    /// One paragraph (in a header or footer, PAGE fields become placeholders).
    fn paragraph(
        &mut self,
        out: &NSMutableAttributedString,
        p: &Paragraph,
        blocks: &[Retained<NSTextBlock>],
        width: f64,
    ) {
        let start = out.length();
        let mark = self.attrs(p.mark);
        if p.style.page_break_before && start > 0 && !self.in_band {
            append(out, "\u{c}", &mark);
        }
        if let Some((m, s)) = &p.marker {
            let a = self.attrs(*s);
            append(out, &(m.clone() + "\t"), &a);
        }
        for s in &p.spans {
            let a = self.attrs(s.style);
            match &s.inline {
                Inline::Text(t) => append(out, t, &a),
                Inline::Tab => append(out, "\t", &a),
                Inline::LineBreak => append(out, "\u{2028}", &a),
                Inline::PageBreak => append(out, "\u{c}", &a),
                Inline::PageNumber => {
                    if self.in_band {
                        self.marks.push(out.length());
                        append(out, "#", &a);
                    }
                }
                Inline::Image { image, width: w, height: h } => {
                    let Some((img, pw, ph)) = self.image(*image) else { continue };
                    let (mut w, mut h) = if *w > 0.0 && *h > 0.0 { (*w, *h) } else { (pw * 0.75, ph * 0.75) };
                    // Never wider than the text or taller than a page.
                    let fit = (width / w).min(self.body.1 * 0.95 / h).min(1.0);
                    if fit.is_finite() && fit > 0.0 {
                        w *= fit;
                        h *= fit;
                    }
                    let att = NSTextAttachment::new();
                    att.setImage(Some(&img));
                    att.setBounds(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w.max(1.0), h.max(1.0))));
                    let s = NSMutableAttributedString::initWithAttributedString(
                        NSMutableAttributedString::alloc(),
                        &NSAttributedString::attributedStringWithAttachment(&att),
                    );
                    out.appendAttributedString(&s);
                }
            }
        }
        append(out, "\n", &mark);
        if p.break_after && !self.in_band {
            append(out, "\u{c}", &mark);
        }
        let style = self.style(p, blocks);
        let range = NSRange::new(start, out.length() - start);
        let k = key!(NSParagraphStyleAttributeName);
        // SAFETY: a paragraph style for its key; the range lies inside `out`.
        unsafe { out.addAttribute_value_range(k, &style, range) };
    }

    fn blocks(
        &mut self,
        out: &NSMutableAttributedString,
        blocks: &[Block],
        outer: &[Retained<NSTextBlock>],
        width: f64,
        cancel: &Cancel,
    ) -> Result<(), Error> {
        for (i, b) in blocks.iter().enumerate() {
            if i % 64 == 0 {
                crate::apple::check(cancel)?;
            }
            match b {
                Block::Para(p) => self.paragraph(out, p, outer, width),
                Block::Table(t) => self.table(out, t, outer, width, cancel)?,
            }
        }
        Ok(())
    }

    fn table(
        &mut self,
        out: &NSMutableAttributedString,
        t: &Table,
        outer: &[Retained<NSTextBlock>],
        width: f64,
        cancel: &Cancel,
    ) -> Result<(), Error> {
        let cols = t.columns.len().max(1);
        let table = NSTextTable::new();
        table.setNumberOfColumns(cols);
        table.setLayoutAlgorithm(NSTextTableLayoutAlgorithm::FixedLayoutAlgorithm);
        table.setCollapsesBorders(true);
        let indent = t.indent.max(0.0).min(width * 0.5);
        if indent > 0.0 {
            table.setWidth_type_forLayer_edge(
                indent,
                NSTextBlockValueType::AbsoluteValueType,
                NSTextBlockLayer::Margin,
                NSRectEdge::MinX,
            );
        }
        let avail = (width - indent).max(36.0);
        let total: f64 = t.columns.iter().sum();
        let widths: Vec<f64> = if total > 0.0 {
            let s = (avail / total).min(1.0);
            t.columns.iter().map(|c| c * s).collect()
        } else {
            vec![avail / cols as f64; cols]
        };
        let black = NSColor::blackColor();
        for (ri, row) in t.rows.iter().enumerate() {
            for cell in row.iter().filter(|c| !c.merged) {
                let col = cell.column.min(cols - 1);
                let span = cell.col_span.max(1).min(cols - col);
                let block = NSTextTableBlock::initWithTable_startingRow_rowSpan_startingColumn_columnSpan(
                    NSTextTableBlock::alloc(),
                    &table,
                    ri as isize,
                    cell.row_span.max(1) as isize,
                    col as isize,
                    span as isize,
                );
                let w: f64 = widths.get(col..col + span).map_or(0.0, |w| w.iter().sum());
                block.setValue_type_forDimension(
                    w.max(8.0),
                    NSTextBlockValueType::AbsoluteValueType,
                    NSTextBlockDimension::Width,
                );
                if t.borders {
                    block.setWidth_type_forLayer(0.5, NSTextBlockValueType::AbsoluteValueType, NSTextBlockLayer::Border);
                    block.setBorderColor(Some(&black));
                }
                for (edge, v) in [
                    (NSRectEdge::MinX, 5.4),
                    (NSRectEdge::MaxX, 5.4),
                    (NSRectEdge::MinY, 1.0),
                    (NSRectEdge::MaxY, 1.0),
                ] {
                    block.setWidth_type_forLayer_edge(v, NSTextBlockValueType::AbsoluteValueType, NSTextBlockLayer::Padding, edge);
                }
                if let Some(s) = cell.shading {
                    block.setBackgroundColor(Some(&rgb(s)));
                }
                let mut blocks: Vec<Retained<NSTextBlock>> = outer.to_vec();
                blocks.push(Retained::into_super(block));
                if cell.blocks.is_empty() {
                    let empty = Paragraph {
                        style: doc::ParaStyle {
                            before: 0.0,
                            after: 0.0,
                            line: LineSpacing::Multiple(1.0),
                            left: 0.0,
                            right: 0.0,
                            first_line: 0.0,
                            align: doc::Align::Left,
                            shading: None,
                            page_break_before: false,
                            keep_with_next: false,
                        },
                        marker: None,
                        mark: 0,
                        spans: Vec::new(),
                        break_after: false,
                    };
                    self.paragraph(out, &empty, &blocks, w);
                } else {
                    self.blocks(out, &cell.blocks, &blocks, (w - 10.8).max(16.0), cancel)?;
                }
            }
        }
        Ok(())
    }

    /// A header or footer, built once (page numbers are filled in per page).
    fn band(&mut self, paras: &[Paragraph]) -> Option<Band> {
        if paras.is_empty() {
            return None;
        }
        let out = NSMutableAttributedString::new();
        let w = self.body.0;
        self.in_band = true;
        self.marks.clear();
        for p in paras {
            self.paragraph(&out, p, &[], w);
        }
        self.in_band = false;
        // No trailing empty line.
        let len = out.length();
        if len > 0 {
            out.deleteCharactersInRange(NSRange::new(len - 1, 1));
        }
        Some(Band {
            text: out,
            marks: std::mem::take(&mut self.marks),
        })
    }
}

/// A Word document laid out page by page.
struct WordPages<'d> {
    text: WordText<'d>,
    storage: Retained<NSTextStorage>,
    lm: Retained<NSLayoutManager>,
    containers: Vec<Retained<NSTextContainer>>,
    page: (f64, f64),
    margins: (f64, f64, f64, f64, f64, f64),
    done: bool,
    /// Header and footer, built on first use.
    bands: Option<(Option<Band>, Option<Band>)>,
}

impl<'d> WordPages<'d> {
    fn new(doc: &'d Document, pane: bool, cancel: &Cancel) -> Result<Self, Error> {
        let mut text = WordText::new(doc, pane);
        let storage = NSTextStorage::new();
        storage.beginEditing();
        let w = text.body.0;
        let r = text.blocks(&storage, &doc.blocks, &[], w, cancel);
        storage.endEditing();
        r?;
        Ok(Self::with_storage(text, storage))
    }

    fn with_storage(text: WordText<'d>, storage: Retained<NSTextStorage>) -> Self {
        let p = text.doc.page;
        let lm = NSLayoutManager::new();
        storage.addLayoutManager(&lm);
        WordPages {
            text,
            storage,
            lm,
            containers: Vec::new(),
            page: (p.width, p.height),
            margins: (p.top, p.right, p.bottom, p.left, p.header, p.footer),
            done: false,
            bands: None,
        }
    }

    /// Lay out one more page; false once everything is laid out (or layout is stuck).
    fn next(&mut self) -> bool {
        if self.done || self.containers.len() >= MAX_PAGES {
            self.done = true;
            return false;
        }
        let total = self.lm.numberOfGlyphs();
        if let Some(last) = self.containers.last() {
            let last = self.lm.glyphRangeForTextContainer(last);
            if last.location + last.length >= total {
                self.done = true;
                return false;
            }
        }
        let c = NSTextContainer::initWithSize(NSTextContainer::alloc(), CGSize::new(self.text.body.0, self.text.body.1));
        c.setLineFragmentPadding(0.0);
        self.lm.addTextContainer(&c);
        let r = self.lm.glyphRangeForTextContainer(&c);
        self.containers.push(c);
        if r.length == 0 && total > 0 {
            // An element taller than a page: stop after a few empty pages.
            let empties = self
                .containers
                .iter()
                .rev()
                .take_while(|c| self.lm.glyphRangeForTextContainer(c).length == 0)
                .count();
            if empties >= MAX_EMPTY_PAGES {
                self.done = true;
                return false;
            }
        }
        true
    }

    fn pages(&self) -> usize {
        self.containers.len()
    }

    fn draw(&mut self, i: usize, ctx: &CGContext) {
        let (w, h) = self.page;
        let (top, _right, bottom, left, header, footer) = self.margins;
        if self.bands.is_none() {
            let doc = self.text.doc;
            self.bands = Some((self.text.band(&doc.header), self.text.band(&doc.footer)));
        }
        let (header_text, footer_text) = match &self.bands {
            Some((h, f)) => (h.as_ref().map(|b| b.for_page(i + 1)), f.as_ref().map(|b| b.for_page(i + 1))),
            None => (None, None),
        };
        let body_w = self.text.body.0;
        let lm = &self.lm;
        let Some(c) = self.containers.get(i) else {
            return;
        };
        flipped(ctx, h, || {
            let range = lm.glyphRangeForTextContainer(c);
            let origin = NSPoint::new(left, top);
            lm.drawBackgroundForGlyphRange_atPoint(range, origin);
            lm.drawGlyphsForGlyphRange_atPoint(range, origin);
            let opts = NSStringDrawingOptions::UsesLineFragmentOrigin;
            if let Some(s) = header_text {
                let r = NSRect::new(NSPoint::new(left, header.min(top)), NSSize::new(body_w, (top - header).max(12.0) * 4.0));
                s.drawWithRect_options_context(r, opts, None);
            }
            if let Some(s) = footer_text {
                let b = s.boundingRectWithSize_options_context(NSSize::new(body_w, h), opts, None);
                let y = (h - footer - b.size.height).max(h - bottom);
                s.drawWithRect_options_context(NSRect::new(NSPoint::new(left, y), NSSize::new(body_w, b.size.height + 2.0)), opts, None);
            }
        });
        let _ = (w, &self.storage);
    }
}

// ---- PowerPoint ----

struct SlideArt {
    fonts: Fonts,
    /// By image index (the deck numbers them from 0 in order of first use).
    images: Vec<Option<CFRetained<CGImage>>>,
    decoder: Decoder,
    size: (f64, f64),
}

impl SlideArt {
    fn new(size: (f64, f64), pane: bool) -> Self {
        SlideArt {
            fonts: Fonts::default(),
            images: Vec::new(),
            decoder: Decoder::new(pane),
            size,
        }
    }

    /// Decode the images a slide brings (their bytes are dropped).
    fn take_images(&mut self, s: &mut Slide) {
        for (i, bytes) in std::mem::take(&mut s.images) {
            // Indexes grow by one per new image; past this many the rest are not drawn.
            if i >= 65_536 {
                continue;
            }
            let img = self.decoder.decode(&bytes);
            if self.images.len() <= i {
                self.images.resize(i + 1, None);
            }
            if let Some(slot) = self.images.get_mut(i) {
                *slot = img;
            }
        }
    }

    fn draw(&mut self, s: &Slide, ctx: &CGContext) {
        let (w, h) = self.size;
        flipped(ctx, h, || {
            let full = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w, h));
            let bg = s.background.unwrap_or([1.0, 1.0, 1.0, 1.0]);
            CGContext::set_rgb_fill_color(Some(ctx), 1.0, 1.0, 1.0, 1.0);
            CGContext::fill_rect(Some(ctx), full);
            CGContext::set_rgb_fill_color(Some(ctx), bg[0], bg[1], bg[2], bg[3]);
            CGContext::fill_rect(Some(ctx), full);
            if let Some(Some(img)) = s.background_image.and_then(|i| self.images.get(i)) {
                draw_image(ctx, img, full, [0.0; 4]);
            }
            CGContext::set_interpolation_quality(Some(ctx), CGInterpolationQuality::High);
            for item in &s.items {
                CGContext::save_g_state(Some(ctx));
                let t = item.transform;
                CGContext::concat_ctm(Some(ctx), CGAffineTransform { a: t[0], b: t[1], c: t[2], d: t[3], tx: t[4], ty: t[5] });
                match &item.kind {
                    ItemKind::Shape(sh) => self.shape(sh, ctx),
                    ItemKind::Picture(p) => {
                        if let Some(Some(img)) = self.images.get(p.image) {
                            let r = p.rect;
                            let rect = CGRect::new(CGPoint::new(r.x, r.y), CGSize::new(r.w, r.h));
                            transform_box(ctx, r, p.rotation, p.flip_h, p.flip_v);
                            draw_image(ctx, img, rect, p.crop);
                        }
                    }
                }
                CGContext::restore_g_state(Some(ctx));
            }
        });
    }

    fn shape(&mut self, sh: &deck::Shape, ctx: &CGContext) {
        let r = sh.rect;
        CGContext::save_g_state(Some(ctx));
        transform_box(ctx, r, sh.rotation, sh.flip_h, sh.flip_v);
        if add_geometry(ctx, r, &sh.geom) {
            if let Some(f) = sh.fill {
                CGContext::set_rgb_fill_color(Some(ctx), f[0], f[1], f[2], f[3]);
                CGContext::fill_path(Some(ctx));
            }
            if let Some((c, w)) = sh.line
                && w > 0.0
                && add_geometry(ctx, r, &sh.geom)
            {
                CGContext::set_rgb_stroke_color(Some(ctx), c[0], c[1], c[2], c[3]);
                CGContext::set_line_width(Some(ctx), w);
                CGContext::stroke_path(Some(ctx));
            }
        }
        CGContext::restore_g_state(Some(ctx));
        if let Some(t) = &sh.text {
            CGContext::save_g_state(Some(ctx));
            // Text turns with its shape but is never mirrored.
            transform_box(ctx, r, sh.rotation, false, false);
            self.text(t, r);
            CGContext::restore_g_state(Some(ctx));
        }
    }

    fn text(&mut self, t: &deck::TextBox, r: deck::Rect) {
        let [l, top, right, bottom] = t.insets;
        let w = (r.w - l - right).max(1.0);
        let box_h = (r.h - top - bottom).max(1.0);
        let out = NSMutableAttributedString::new();
        let n = t.paras.len();
        for (pi, p) in t.paras.iter().enumerate() {
            let start = out.length();
            let first = p.runs.first();
            if let Some(b) = &p.bullet {
                let size = first.map_or(p.end_size, |r| r.size) * b.scale;
                let color = b.color.or(first.map(|r| r.color)).unwrap_or([0.0, 0.0, 0.0, 1.0]);
                let face = first.map_or("", |r| &*r.font);
                let a = Attrs::default()
                    .set(key!(NSFontAttributeName), self.fonts.get(face, size, false, false).into())
                    .set(key!(NSForegroundColorAttributeName), rgba(color).into())
                    .dict();
                append(&out, &(b.text.clone() + "\t"), &a);
            }
            for run in &p.runs {
                if run.text.is_empty() {
                    continue;
                }
                let mut a = Attrs::default()
                    .set(key!(NSFontAttributeName), self.fonts.get(&run.font, run.size, run.bold, run.italic).into())
                    .set(key!(NSForegroundColorAttributeName), rgba(run.color).into());
                if run.underline {
                    a = a.set(key!(NSUnderlineStyleAttributeName), NSNumber::new_isize(1).into());
                }
                if run.strike {
                    a = a.set(key!(NSStrikethroughStyleAttributeName), NSNumber::new_isize(1).into());
                }
                append(&out, &run.text, &a.dict());
            }
            let end_font = self.fonts.get(first.map_or("", |r| &*r.font), p.end_size, false, false);
            let end = Attrs::default().set(key!(NSFontAttributeName), end_font.into()).dict();
            if out.length() == start {
                // An empty paragraph still takes a line.
                append(&out, "\u{200B}", &end);
            }
            if pi + 1 < n {
                append(&out, "\n", &end);
            }
            let ps = NSMutableParagraphStyle::new();
            ps.setAlignment(align(p.align));
            ps.setHeadIndent(p.margin_left);
            ps.setFirstLineHeadIndent((p.margin_left + p.indent).max(0.0));
            ps.setTabStops(Some(&tab_stop(p.margin_left)));
            ps.setParagraphSpacingBefore(if pi == 0 { 0.0 } else { p.before });
            ps.setParagraphSpacing(p.after);
            if let Some(m) = p.line_multiple {
                ps.setLineHeightMultiple(m * 0.95);
            }
            if let Some(e) = p.line_exact {
                ps.setMinimumLineHeight(e);
                ps.setMaximumLineHeight(e);
            }
            if !t.wrap {
                ps.setLineBreakMode(NSLineBreakMode::ByClipping);
            }
            let range = NSRange::new(start, out.length() - start);
            let k = key!(NSParagraphStyleAttributeName);
            // SAFETY: a paragraph style for its key; the range lies inside `out`.
            unsafe { out.addAttribute_value_range(k, &ps, range) };
        }
        let opts = NSStringDrawingOptions::UsesLineFragmentOrigin;
        // Unwrapped text keeps its natural width, overflowing about its alignment.
        let (draw_w, x) = if t.wrap {
            (w, r.x + l)
        } else {
            let natural = out
                .boundingRectWithSize_options_context(NSSize::new(1.0e6, 1.0e7), opts, None)
                .size
                .width
                .ceil()
                .max(w);
            let shift = match t.paras.first().map(|p| p.align) {
                Some(doc::Align::Center) => (w - natural) / 2.0,
                Some(doc::Align::Right) => w - natural,
                _ => 0.0,
            };
            (natural, r.x + l + shift)
        };
        let size = out.boundingRectWithSize_options_context(NSSize::new(draw_w, 1.0e7), opts, None).size;
        let dy = match t.anchor {
            deck::Anchor::Top => 0.0,
            deck::Anchor::Middle => (box_h - size.height) / 2.0,
            deck::Anchor::Bottom => box_h - size.height,
        };
        let rect = NSRect::new(
            NSPoint::new(x, r.y + top + dy),
            NSSize::new(draw_w, size.height.max(box_h) + 2.0),
        );
        out.drawWithRect_options_context(rect, opts, None);
    }
}

/// Rotate about the box centre and mirror (flips), in y-down page coordinates.
fn transform_box(ctx: &CGContext, r: deck::Rect, rotation: f64, flip_h: bool, flip_v: bool) {
    if rotation == 0.0 && !flip_h && !flip_v {
        return;
    }
    let (cx, cy) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
    CGContext::translate_ctm(Some(ctx), cx, cy);
    if rotation != 0.0 {
        CGContext::rotate_ctm(Some(ctx), rotation.to_radians());
    }
    CGContext::scale_ctm(Some(ctx), if flip_h { -1.0 } else { 1.0 }, if flip_v { -1.0 } else { 1.0 });
    CGContext::translate_ctm(Some(ctx), -cx, -cy);
}

/// Add the geometry's path to the context; false when there is nothing to draw.
fn add_geometry(ctx: &CGContext, r: deck::Rect, g: &Geom) -> bool {
    let rect = CGRect::new(CGPoint::new(r.x, r.y), CGSize::new(r.w, r.h));
    CGContext::begin_path(Some(ctx));
    match g {
        Geom::Rect => CGContext::add_rect(Some(ctx), rect),
        Geom::Ellipse => CGContext::add_ellipse_in_rect(Some(ctx), rect),
        Geom::RoundRect(f) => {
            let rad = (r.w.min(r.h) * f).max(0.0).min(r.w.min(r.h) / 2.0);
            let (x0, y0, x1, y1) = (r.x, r.y, r.x + r.w, r.y + r.h);
            let c = Some(ctx);
            CGContext::move_to_point(c, x0 + rad, y0);
            CGContext::add_arc_to_point(c, x1, y0, x1, y1, rad);
            CGContext::add_arc_to_point(c, x1, y1, x0, y1, rad);
            CGContext::add_arc_to_point(c, x0, y1, x0, y0, rad);
            CGContext::add_arc_to_point(c, x0, y0, x1, y0, rad);
            CGContext::close_path(c);
        }
        Geom::Line => {
            CGContext::move_to_point(Some(ctx), r.x, r.y);
            CGContext::add_line_to_point(Some(ctx), r.x + r.w, r.y + r.h);
        }
        Geom::Path(cmds) => {
            let p = |x: f64, y: f64| (r.x + x * r.w, r.y + y * r.h);
            for c in cmds {
                match *c {
                    PathCmd::Move(x, y) => {
                        let (x, y) = p(x, y);
                        CGContext::move_to_point(Some(ctx), x, y);
                    }
                    PathCmd::Line(x, y) => {
                        let (x, y) = p(x, y);
                        CGContext::add_line_to_point(Some(ctx), x, y);
                    }
                    PathCmd::Quad(a, b, x, y) => {
                        let ((a, b), (x, y)) = (p(a, b), p(x, y));
                        CGContext::add_quad_curve_to_point(Some(ctx), a, b, x, y);
                    }
                    PathCmd::Cubic(a, b, c2, d, x, y) => {
                        let ((a, b), (c2, d), (x, y)) = (p(a, b), p(c2, d), p(x, y));
                        CGContext::add_curve_to_point(Some(ctx), a, b, c2, d, x, y);
                    }
                    PathCmd::Close => CGContext::close_path(Some(ctx)),
                }
            }
        }
        Geom::Unsupported => return false,
    }
    true
}

/// An image in a y-down context (drawn upright), with fractional crops.
fn draw_image(ctx: &CGContext, img: &CGImage, rect: CGRect, crop: [f64; 4]) {
    let (iw, ih) = (CGImage::width(Some(img)) as f64, CGImage::height(Some(img)) as f64);
    let [l, t, r, b] = crop.map(|v| v.clamp(0.0, 0.95));
    let cropped;
    let img = if l + r > 0.0 || t + b > 0.0 {
        let sub = CGRect::new(
            CGPoint::new((l * iw).floor(), (t * ih).floor()),
            CGSize::new((iw * (1.0 - l - r)).max(1.0).ceil(), (ih * (1.0 - t - b)).max(1.0).ceil()),
        );
        match CGImage::with_image_in_rect(Some(img), sub) {
            Some(c) => {
                cropped = c;
                &*cropped
            }
            None => img,
        }
    } else {
        img
    };
    CGContext::save_g_state(Some(ctx));
    CGContext::translate_ctm(Some(ctx), rect.origin.x, rect.origin.y + rect.size.height);
    CGContext::scale_ctm(Some(ctx), 1.0, -1.0);
    CGContext::draw_image(Some(ctx), CGRect::new(CGPoint::new(0.0, 0.0), rect.size), Some(img));
    CGContext::restore_g_state(Some(ctx));
}

// ---- jobs ----

/// What a job hands `prepare`.
pub(crate) enum First {
    /// The viewer: page 1 (or all pages) as PDF, the page size, and whether more follow.
    Pdf {
        data: Vec<u8>,
        more: bool,
        slides: Option<usize>,
    },
    /// The pane: page 1 as a bitmap.
    Image {
        image: CFRetained<CGImage>,
        slides: Option<usize>,
    },
}

/// What a job sends: its first page (to `prepare`), later chunks and the end (to the main
/// thread, or to `render_pdf`).
enum Msg {
    First(Result<First, Error>),
    Pages(Vec<u8>),
    Done,
}

static NEXT_JOB: AtomicU64 = AtomicU64::new(1);

struct Job {
    id: u64,
    /// The request's cancel flag (switching files, closing the viewer).
    request: Cancel,
    /// This job's own stop flag (its view is gone, it timed out, or `prepare` gave up).
    stop: Cancel,
    /// Where the first page goes (taken when sent).
    first: Option<Arc<Mailbox>>,
    /// Later chunks go here instead of to the main thread (`render_pdf`).
    sink: Option<Arc<Mailbox>>,
    started: Instant,
}

/// Messages from a job's thread to whoever waits for them.
#[derive(Default)]
struct Mailbox {
    queue: Mutex<VecDeque<Msg>>,
    ready: Condvar,
}

impl Mailbox {
    fn send(&self, m: Msg) {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).push_back(m);
        self.ready.notify_one();
    }

    /// The next message, or None after `timeout`.
    fn recv(&self, timeout: Duration) -> Option<Msg> {
        let q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        let (mut q, _) = self
            .ready
            .wait_timeout_while(q, timeout, |q| q.is_empty())
            .unwrap_or_else(|e| e.into_inner());
        q.pop_front()
    }
}

impl Job {
    fn halted(&self) -> bool {
        if self.request.load(Ordering::Relaxed) || self.started.elapsed() > JOB_TIME {
            self.stop.store(true, Ordering::Relaxed);
        }
        self.stop.load(Ordering::Relaxed)
    }

    fn first(&mut self, r: Result<First, Error>) {
        if let Some(b) = self.first.take() {
            b.send(Msg::First(r));
        }
    }

    fn post(&self, msg: Msg) {
        if let Some(b) = &self.sink {
            b.send(msg);
            return;
        }
        let (id, stop) = (self.id, self.stop.clone());
        dispatch2::DispatchQueue::main().exec_async(move || {
            objc2::rc::autoreleasepool(|_| deliver(id, msg, &stop));
        });
    }
}

unsafe extern "C" {
    fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
}

/// A job started on a thread of its own, its first page not yet received.
pub(crate) struct Pending {
    rx: Arc<Mailbox>,
    id: u64,
    stop: Cancel,
    /// Set once the first page was handed on; a job dropped before that is stopped (nothing
    /// would ever show its pages).
    taken: bool,
}

impl Drop for Pending {
    fn drop(&mut self) {
        if !self.taken {
            self.stop.store(true, Ordering::Relaxed);
            post_release(self.id, &self.stop);
        }
    }
}

/// A job whose first page was taken: its later chunks are for a view that may or may not be
/// built. Dropped without the view having attached (the result was discarded, the file is no
/// longer current), it stops the job and frees any chunks already queued for it.
pub(crate) struct JobHandle {
    id: u64,
    stop: Cancel,
}

impl Drop for JobHandle {
    fn drop(&mut self) {
        post_release(self.id, &self.stop);
    }
}

/// Have the main thread release job `id` (after any attach that is already running there).
fn post_release(id: u64, stop: &Cancel) {
    let stop = stop.clone();
    dispatch2::DispatchQueue::main().exec_async(move || release(id, &stop));
}

/// Start `work` on a thread of its own (8 MB stack; TextKit objects stay on it).
pub(crate) fn start(
    cancel: &Cancel,
    work: impl FnOnce(&mut JobCtx) + Send + 'static,
) -> Result<Pending, Error> {
    start_with(cancel, work, None)
}

fn start_with(
    cancel: &Cancel,
    work: impl FnOnce(&mut JobCtx) + Send + 'static,
    sink: Option<Arc<Mailbox>>,
) -> Result<Pending, Error> {
    let rx = sink.clone().unwrap_or_default();
    let tx = rx.clone();
    let id = NEXT_JOB.fetch_add(1, Ordering::Relaxed);
    let stop: Cancel = Arc::new(AtomicBool::new(false));
    let mut job = Job {
        id,
        request: cancel.clone(),
        stop: stop.clone(),
        first: Some(tx),
        sink,
        started: Instant::now(),
    };
    std::thread::Builder::new()
        .name("ferrite-pages".into())
        .stack_size(8 << 20)
        .spawn(move || {
            let mut ctx = JobCtx { job: &mut job };
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&mut ctx)));
            if r.is_err() {
                job.first(Err(Error::Malformed("renderer panicked".into())));
            }
            job.post(Msg::Done);
            // Layout and drawing free a lot of small blocks; hand those pages back to macOS so
            // they don't stay in Ferrite's footprint.
            // SAFETY: a null zone means "all zones"; goal 0 means "as much as possible".
            unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
        })
        .map_err(Error::Io)?;
    Ok(Pending {
        rx,
        id,
        stop,
        taken: false,
    })
}

impl Pending {
    /// Wait for the first page, polling `cancel`; returns it and the id later chunks are
    /// posted under.
    pub(crate) fn wait(mut self, cancel: &Cancel) -> Result<(First, JobHandle), Error> {
        let started = Instant::now();
        loop {
            if cancel.load(Ordering::Relaxed) {
                self.stop.store(true, Ordering::Relaxed);
                return Err(Error::Cancelled);
            }
            match self.rx.recv(POLL) {
                Some(Msg::First(Ok(first))) => {
                    self.taken = true;
                    let handle = JobHandle {
                        id: self.id,
                        stop: self.stop.clone(),
                    };
                    return Ok((first, handle));
                }
                Some(Msg::First(Err(e))) => return Err(e),
                // The job ended without a first page.
                Some(Msg::Done) => return Err(Error::Malformed("renderer stopped".into())),
                Some(Msg::Pages(_)) => {}
                None if started.elapsed() < FIRST_TIMEOUT => {}
                None => {
                    self.stop.store(true, Ordering::Relaxed);
                    return Err(Error::TooLarge);
                }
            }
        }
    }
}

/// The running job, as its work sees it.
pub(crate) struct JobCtx<'j> {
    job: &'j mut Job,
}

impl JobCtx<'_> {
    fn halted(&self) -> bool {
        self.job.halted()
    }
    fn first(&mut self, r: Result<First, Error>) {
        self.job.first(r);
    }
    fn more(&self, pdf: Vec<u8>) {
        self.job.post(Msg::Pages(pdf));
    }
    /// The flag model readers poll (set when the request is cancelled or the job stops).
    fn stop_flag(&self) -> Cancel {
        self.job.halted();
        self.job.stop.clone()
    }
}

/// Render a file's pages: the first to `prepare` (a bitmap `width_px` wide for the pane, else
/// PDF), the rest in chunks (viewer only).
pub(crate) fn work(path: std::path::PathBuf, format: Format, pane: Option<f64>) -> impl FnOnce(&mut JobCtx) + Send + 'static {
    move |ctx: &mut JobCtx| {
        let r = objc2::rc::autoreleasepool(|_| match format {
            Format::Word => word(&path, pane, ctx),
            Format::Slides => slides(&path, pane, ctx),
        });
        if let Err(e) = r {
            ctx.first(Err(e));
        }
    }
}

fn word(path: &Path, pane: Option<f64>, ctx: &mut JobCtx) -> Result<(), Error> {
    let flag = ctx.stop_flag();
    let opts = if pane.is_some() { doc::Options::PANE } else { doc::Options::VIEWER };
    // A file the model cannot read goes to Quick Look (out of process, with its own limits).
    let model = doc::read(path, &opts, &flag)?;
    let mut pages = WordPages::new(&model, pane.is_some(), &flag)?;
    let size = pages.page;
    if ctx.halted() {
        return Err(Error::Cancelled);
    }
    pages.next();
    if let Some(width) = pane {
        let image = raster(size, width, |c| pages.draw(0, c)).ok_or(Error::Unsupported)?;
        ctx.first(Ok(First::Image { image, slides: None }));
        return Ok(());
    }
    let mut out = PdfOut::new(size.0, size.1).ok_or(Error::Unsupported)?;
    out.page(|c| pages.draw(0, c));
    let more = pages.next();
    ctx.first(Ok(First::Pdf {
        data: out.finish(),
        more,
        slides: None,
    }));
    if !more {
        return Ok(());
    }
    // Page i has been laid out (by `next`) before it is drawn.
    let mut i = 1;
    loop {
        let t = Instant::now();
        let Some(mut chunk) = PdfOut::new(size.0, size.1) else { break };
        let mut last = false;
        while t.elapsed() < CHUNK_TIME {
            if ctx.halted() {
                return Ok(());
            }
            chunk.page(|c| pages.draw(i, c));
            i += 1;
            if !objc2::rc::autoreleasepool(|_| pages.next()) {
                last = true;
                break;
            }
        }
        if chunk.pages > 0 {
            ctx.more(chunk.finish());
        }
        if last || i >= pages.pages() && pages.done {
            break;
        }
    }
    Ok(())
}

fn slides(path: &Path, pane: Option<f64>, ctx: &mut JobCtx) -> Result<(), Error> {
    let flag = ctx.stop_flag();
    let opts = if pane.is_some() { deck::Options::PANE } else { deck::Options::VIEWER };
    let mut d = Deck::open(path, &opts, &flag)?;
    let size = (d.width, d.height);
    let count = d.slide_count();
    if count == 0 {
        return Err(Error::Unsupported);
    }
    let mut art = SlideArt::new(size, pane.is_some());
    // A slide that cannot be read is drawn blank (its background only).
    let slide = |d: &mut Deck, art: &mut SlideArt, i: usize| -> Result<Slide, Error> {
        match d.slide(i) {
            Ok(mut s) => {
                art.take_images(&mut s);
                Ok(s)
            }
            Err(Error::Cancelled) => Err(Error::Cancelled),
            Err(_) => Ok(Slide::default()),
        }
    };
    let s = slide(&mut d, &mut art, 0)?;
    if let Some(width) = pane {
        let image = raster(size, width, |c| art.draw(&s, c)).ok_or(Error::Unsupported)?;
        ctx.first(Ok(First::Image { image, slides: Some(count) }));
        return Ok(());
    }
    let mut out = PdfOut::new(size.0, size.1).ok_or(Error::Unsupported)?;
    out.page(|c| art.draw(&s, c));
    drop(s);
    let total = count.min(MAX_PAGES);
    ctx.first(Ok(First::Pdf {
        data: out.finish(),
        more: total > 1,
        slides: Some(count),
    }));
    let mut i = 1;
    while i < total {
        let t = Instant::now();
        let Some(mut chunk) = PdfOut::new(size.0, size.1) else { break };
        while i < total && t.elapsed() < CHUNK_TIME {
            if ctx.halted() {
                return Ok(());
            }
            let s = match slide(&mut d, &mut art, i) {
                Ok(s) => s,
                Err(_) => return Ok(()),
            };
            chunk.page(|c| art.draw(&s, c));
            i += 1;
        }
        if chunk.pages > 0 {
            ctx.more(chunk.finish());
        }
    }
    Ok(())
}

/// Every page of a Word or PowerPoint file as one PDF and its page count, synchronously
/// (tests and tools; any thread).
pub fn render_pdf(path: &Path, cancel: &Cancel) -> Result<(Vec<u8>, usize), Error> {
    let format = format_of(path).ok_or(Error::Unsupported)?;
    let rx: Arc<Mailbox> = Arc::default();
    let (first, _) = start_with(cancel, work(path.to_path_buf(), format, None), Some(rx.clone()))?.wait(cancel)?;
    let First::Pdf { data, more, .. } = first else {
        return Err(Error::Unsupported);
    };
    let mut chunks = vec![data];
    if more {
        while let Some(msg) = rx.recv(JOB_TIME) {
            match msg {
                Msg::Pages(d) => chunks.push(d),
                Msg::Done => break,
                Msg::First(_) => {}
            }
        }
    }
    merge(&chunks).ok_or(Error::Unsupported)
}

/// Page 1 of a Word or PowerPoint file drawn `width_px` wide, as the pane shows it.
pub fn render_first_page(path: &Path, width_px: f64, cancel: &Cancel) -> Result<CFRetained<CGImage>, Error> {
    let format = format_of(path).ok_or(Error::Unsupported)?;
    match run_first(cancel, work(path.to_path_buf(), format, Some(width_px)))? {
        First::Image { image, .. } => Ok(image),
        First::Pdf { .. } => Err(Error::Unsupported),
    }
}

fn run_first(cancel: &Cancel, work: impl FnOnce(&mut JobCtx) + Send + 'static) -> Result<First, Error> {
    Ok(start_with(cancel, work, Some(Arc::default()))?.wait(cancel)?.0)
}

// ---- delivery to the main thread ----

/// Where a job's later chunks go: the document and views being shown, or chunks waiting for
/// them. Main thread only.
#[derive(Default)]
struct Slot {
    doc: Option<Weak<PDFDocument>>,
    view: Option<Weak<PDFView>>,
    thumbs: Option<Weak<PDFThumbnailView>>,
    queued: Vec<Vec<u8>>,
    done: bool,
}

thread_local! {
    /// Jobs whose chunks are still to come (a handful at most).
    static SLOTS: RefCell<Vec<(u64, Slot)>> = const { RefCell::new(Vec::new()) };
}

/// Test hook: jobs with a slot (chunks waiting for, or going into, a view). Main thread.
#[doc(hidden)]
pub fn pending_jobs() -> usize {
    SLOTS.with(|s| s.borrow().len())
}

/// Chunks taken out of a slot to insert with the slot table not borrowed (PDFKit may run a
/// nested run loop that delivers more).
struct Batch {
    doc: Option<Retained<PDFDocument>>,
    view: Option<Retained<PDFView>>,
    thumbs: Option<Retained<PDFThumbnailView>>,
    queued: Vec<Vec<u8>>,
    done: bool,
}

/// Apply `f` to job `id`'s slot (made on first use); `f` returns whether to remove it.
fn with_slot<T>(id: u64, f: impl FnOnce(&mut Slot) -> (T, bool)) -> T {
    SLOTS.with(|slots| {
        let mut slots = slots.borrow_mut();
        let i = match slots.iter().position(|(j, _)| *j == id) {
            Some(i) => i,
            None => {
                slots.push((id, Slot::default()));
                slots.len() - 1
            }
        };
        let (out, remove) = f(&mut slots[i].1);
        if remove {
            slots.swap_remove(i);
        }
        out
    })
}

fn take(slot: &mut Slot) -> Batch {
    Batch {
        doc: slot.doc.as_ref().and_then(Weak::load),
        view: slot.view.as_ref().and_then(Weak::load),
        thumbs: slot.thumbs.as_ref().and_then(Weak::load),
        queued: std::mem::take(&mut slot.queued),
        done: slot.done,
    }
}

fn deliver(id: u64, msg: Msg, stop: &Cancel) {
    let batch = with_slot(id, |slot| {
        match msg {
            Msg::Pages(d) => slot.queued.push(d),
            Msg::Done => slot.done = true,
            Msg::First(_) => {}
        }
        if slot.doc.is_none() {
            // No view yet: keep the chunks unless the job was stopped (no view will come).
            (None, stop.load(Ordering::Relaxed))
        } else {
            (Some(take(slot)), false)
        }
    });
    if let Some(b) = batch {
        insert(id, b, stop);
    }
}

/// The view for job `id` exists: chunks go into `doc` from now on.
fn attach(id: u64, doc: &PDFDocument, view: &PDFView, thumbs: &PDFThumbnailView, stop: &Cancel) {
    let b = with_slot(id, |slot| {
        slot.doc = Some(Weak::from(doc));
        slot.view = Some(Weak::from(view));
        slot.thumbs = Some(Weak::from(thumbs));
        (take(slot), false)
    });
    insert(id, b, stop);
}

/// The job's handle is gone: without an attached view, stop the job and free its chunks.
fn release(id: u64, stop: &Cancel) {
    let found = SLOTS.with(|slots| slots.borrow().iter().any(|(j, _)| *j == id));
    if !found {
        // No chunk has arrived yet: a stopped job's later ones are dropped on arrival.
        stop.store(true, Ordering::Relaxed);
        return;
    }
    with_slot(id, |slot| {
        let orphan = slot.doc.is_none();
        if orphan {
            stop.store(true, Ordering::Relaxed);
        }
        ((), orphan)
    });
}

/// Insert a batch of chunks; drop the slot once the job is done or its document is gone.
fn insert(id: u64, b: Batch, stop: &Cancel) {
    let Some(doc) = b.doc else {
        stop.store(true, Ordering::Relaxed);
        with_slot(id, |_| ((), true));
        return;
    };
    for data in b.queued {
        let nsdata = NSData::from_vec(data);
        // SAFETY: PDFKit on the main thread; pages from a document of our own data.
        unsafe {
            let Some(more) = PDFDocument::initWithData(PDFDocument::alloc(), &nsdata) else { continue };
            for i in 0..more.pageCount() {
                if let Some(p) = more.pageAtIndex(i) {
                    doc.insertPage_atIndex(&p, doc.pageCount());
                }
            }
        }
    }
    // SAFETY: PDFKit views on the main thread.
    unsafe {
        if let Some(v) = &b.view {
            v.layoutDocumentView();
        }
        // The strip picks up the new pages when re-pointed at the view, which also resets its
        // scroll: do it once, when the last chunk is in.
        if b.done
            && let (Some(t), Some(v)) = (&b.thumbs, &b.view)
        {
            t.setPDFView(Some(v));
        }
    }
    if b.done {
        with_slot(id, |_| ((), true));
    }
}

/// One PDF of several (pages, in order).
fn merge(chunks: &[Vec<u8>]) -> Option<(Vec<u8>, usize)> {
    if chunks.len() == 1 {
        let data = NSData::with_bytes(&chunks[0]);
        // SAFETY: a document of our own data.
        let n = unsafe { PDFDocument::initWithData(PDFDocument::alloc(), &data)?.pageCount() };
        return Some((chunks[0].clone(), n));
    }
    // SAFETY: PDFKit documents of our own data, used on this thread only.
    unsafe {
        let doc = PDFDocument::initWithData(PDFDocument::alloc(), &NSData::with_bytes(chunks.first()?))?;
        for c in &chunks[1..] {
            let more = PDFDocument::initWithData(PDFDocument::alloc(), &NSData::with_bytes(c))?;
            for i in 0..more.pageCount() {
                if let Some(p) = more.pageAtIndex(i) {
                    doc.insertPage_atIndex(&p, doc.pageCount());
                }
            }
        }
        let n = doc.pageCount();
        Some((doc.dataRepresentation()?.to_vec(), n))
    }
}

/// The viewer's paged view of a job's first chunk; later chunks are inserted as they arrive.
pub(crate) fn pages_view(
    data: Vec<u8>,
    job: Option<&JobHandle>,
    size: (f64, f64),
    mtm: objc2_foundation::MainThreadMarker,
) -> Retained<objc2_app_kit::NSView> {
    let nsdata = NSData::from_vec(data);
    // SAFETY: a document of our own data.
    let doc = unsafe { PDFDocument::initWithData(PDFDocument::alloc(), &nsdata) };
    let (view, pdf, thumbs) = crate::apple::pdf_viewer_doc(doc.as_deref(), size, mtm);
    if let (Some(job), Some(doc)) = (job, doc) {
        attach(job.id, &doc, &pdf, &thumbs, &job.stop);
    }
    view
}
