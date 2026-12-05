//! Apple-framework renderers: image, SVG, PDF, media, Office and the Quick Look fallback.
//!
//! `prepare` runs on a background queue and only does thread-safe work: ImageIO / CoreGraphics
//! decoding, AVFoundation metadata and poster frames, file reads, and Quick Look thumbnailing.
//! Quick Look is asynchronous; `prepare` waits for its completion handler (which runs on a Quick
//! Look queue, never the main thread) for at most `QL_TIMEOUT`, polling `cancel` meanwhile, and
//! falls back to the file icon on timeout or error. Views are only created in `into_view` on the
//! main thread.

use crate::{Facts, Prepared, Purpose, Renderer, Request};
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2_quartz_core::CALayer;
use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSBezelStyle, NSBitmapImageRep, NSButton, NSImage, NSImageScaling,
    NSImageView, NSSegmentSwitchTracking, NSSegmentedControl, NSView, NSWorkspace,
};
use objc2_av_foundation::{
    AVAssetImageGenerator, AVMediaTypeAudio, AVMediaTypeVideo, AVPlayer, AVURLAsset,
};
use objc2_av_kit::AVPlayerView;
use objc2_core_foundation::{
    CGAffineTransform, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType, CFURL, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapContextCreateImage, CGColorSpace, CGContext, CGImage,
    CGImageAlphaInfo, CGPDFBox, CGPDFDictionary, CGPDFDocument, CGPDFPage, CGPDFString,
    CGPDFStringRef,
};
use objc2_core_media::{CMFormatDescription, CMTime};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSDictionary, NSError, NSNumber, NSObjectProtocol, NSPoint, NSRect,
    NSSize, NSString, NSURL,
};
use objc2_image_io::{
    CGImageSource, CGImageSourceStatus, kCGImageSourceCreateThumbnailFromImageAlways,
    kCGImageSourceCreateThumbnailWithTransform, kCGImageSourceShouldCacheImmediately,
    kCGImageSourceThumbnailMaxPixelSize,
};
use objc2_pdf_kit::{PDFDisplayMode, PDFDocument, PDFThumbnailView, PDFView};
use objc2_quick_look_thumbnailing::{
    QLThumbnailGenerationRequest, QLThumbnailGenerationRequestRepresentationTypes,
    QLThumbnailGenerator, QLThumbnailRepresentation,
};
use objc2_quick_look_ui::{QLPreviewItem, QLPreviewView, QLPreviewViewStyle};
use preview::{Cancel, Error, Limits};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// `Request` carries no backing scale and `prepare` runs off the main thread (no NSScreen), so
/// pane bitmaps are sized for a Retina display; on a 1× display that is twice the pixels needed.
pub(crate) const SCALE: f64 = 2.0;
/// Longest side of a full image decoded for the viewer (8192² RGBA ≈ 256 MB worst case).
const VIEWER_MAX_PX: f64 = 8192.0;
/// Longest side of the throwaway decode that checks a rotated or animated image has data.
const PROBE_PX: f64 = 64.0;
const MIN_ZOOM: f64 = 0.1;
const MAX_ZOOM: f64 = 8.0;
/// How long `prepare` waits for a Quick Look thumbnail before showing the file icon.
const QL_TIMEOUT: Duration = Duration::from_secs(5);
const QL_POLL: Duration = Duration::from_millis(50);

// ---- helpers ----

pub(crate) fn check(cancel: &Cancel) -> Result<(), Error> {
    if cancel.load(Ordering::Relaxed) {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

pub(crate) fn ns_url(p: &Path) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(&p.to_string_lossy()))
}

fn cf_url(p: &Path) -> Result<CFRetained<CFURL>, Error> {
    CFURL::from_file_path(p).ok_or_else(|| Error::Malformed("bad path".into()))
}

pub(crate) fn rect(w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w, h))
}

fn dims(w: f64, h: f64) -> String {
    format!("{} × {}", w.round() as i64, h.round() as i64)
}

/// `0:07`, `3:25`, `1:02:03`.
fn clock(secs: f64) -> String {
    let s = if secs.is_finite() && secs > 0.0 {
        secs.round() as u64
    } else {
        0
    };
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// ImageIO property dictionaries are toll-free bridged to NSDictionary.
pub(crate) fn bridged(cf: &CFDictionary) -> &NSDictionary<NSString, AnyObject> {
    // SAFETY: CFDictionary and NSDictionary are toll-free bridged; ImageIO keys are strings.
    unsafe { &*(cf as *const CFDictionary).cast() }
}

fn lookup(d: &NSDictionary<NSString, AnyObject>, key: &str) -> Option<Retained<AnyObject>> {
    d.objectForKey(&NSString::from_str(key))
}

pub(crate) fn number(d: &NSDictionary<NSString, AnyObject>, key: &str) -> Option<f64> {
    lookup(d, key)?
        .downcast::<NSNumber>()
        .ok()
        .map(|n| n.doubleValue())
}

fn string(d: &NSDictionary<NSString, AnyObject>, key: &str) -> Option<String> {
    let s = lookup(d, key)?.downcast::<NSString>().ok()?.to_string();
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_string())
}

fn sub_dict(
    d: &NSDictionary<NSString, AnyObject>,
    key: &str,
) -> Option<Retained<NSDictionary<NSString, AnyObject>>> {
    let any = lookup(d, key)?.downcast::<NSDictionary>().ok()?;
    // SAFETY: checked to be a dictionary; ImageIO sub-dictionaries have string keys.
    Some(unsafe { Retained::cast_unchecked(any) })
}

/// An NSImage backed by exactly this bitmap (no re-rendering at the screen's scale), `points`
/// big; `None` means one point per pixel.
pub(crate) fn ns_image(cg: &CGImage, points: Option<NSSize>) -> Retained<NSImage> {
    let rep = NSBitmapImageRep::initWithCGImage(NSBitmapImageRep::alloc(), cg);
    let size = points.unwrap_or_else(|| {
        NSSize::new(
            CGImage::width(Some(cg)) as f64,
            CGImage::height(Some(cg)) as f64,
        )
    });
    rep.setSize(size);
    let img = NSImage::initWithSize(NSImage::alloc(), size);
    img.addRepresentation(&rep);
    img
}

/// A CGImage shown at `SCALE` pixels per point.
pub(crate) fn retina_image(cg: &CGImage) -> Retained<NSImage> {
    let (w, h) = (
        CGImage::width(Some(cg)) as f64,
        CGImage::height(Some(cg)) as f64,
    );
    ns_image(cg, Some(NSSize::new(w / SCALE, h / SCALE)))
}

pub(crate) fn icon(path: &Path) -> Retained<NSImage> {
    NSWorkspace::sharedWorkspace().iconForFile(&NSString::from_str(&path.to_string_lossy()))
}

pub(crate) fn image_view(
    image: &NSImage,
    size: (f64, f64),
    mtm: MainThreadMarker,
) -> Retained<NSImageView> {
    let iv = NSImageView::initWithFrame(NSImageView::alloc(mtm), rect(size.0, size.1));
    iv.setImage(Some(image));
    iv.setImageScaling(NSImageScaling::ScaleProportionallyDown);
    iv.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    iv
}

/// A scroll view the user can pinch-zoom (0.1–8×). Until they zoom, it fits the content to the
/// window on every resize, never enlarging past `max_fit` (1 for bitmaps); content smaller than
/// the window stays centred.
fn zoomable(
    doc: &NSView,
    content: NSSize,
    viewport: (f64, f64),
    max_fit: f64,
    mtm: MainThreadMarker,
) -> Retained<NSView> {
    let sv = crate::zoom::ZoomScrollView::new(
        mtm,
        rect(viewport.0, viewport.1),
        content,
        MIN_ZOOM,
        MAX_ZOOM,
        max_fit,
    );
    sv.setHasVerticalScroller(true);
    sv.setHasHorizontalScroller(true);
    sv.setAutohidesScrollers(true);
    sv.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    doc.setFrame(rect(content.width, content.height));
    sv.setDocumentView(Some(doc));
    sv.refit();
    Retained::into_super(Retained::into_super(sv))
}

/// The affine transform that shows stored pixels the way EXIF `orientation` (1–8) says, in
/// y-up layer coordinates: an optional left-right mirror, then a turn (positive =
/// counter-clockwise).
fn exif_transform(orientation: u8) -> CGAffineTransform {
    use std::f64::consts::{FRAC_PI_2, PI};
    let (mirror, turn) = match orientation {
        2 => (true, 0.0),
        3 => (false, PI),
        4 => (true, PI), // mirror top-bottom
        5 => (true, FRAC_PI_2),
        6 => (false, -FRAC_PI_2),
        7 => (true, -FRAC_PI_2),
        8 => (false, FRAC_PI_2),
        _ => (false, 0.0),
    };
    let (sin, cos) = turn.sin_cos();
    let (sin, cos) = (sin.round(), cos.round());
    let m = if mirror { -1.0 } else { 1.0 };
    // Row-vector convention: p' = p · S · R, S = [m 0; 0 1], R = [cos sin; -sin cos].
    CGAffineTransform {
        a: m * cos,
        b: m * sin,
        c: -sin,
        d: cos,
        tx: 0.0,
        ty: 0.0,
    }
}

/// A view `shown` big (points = pixels) showing `image` turned and mirrored per its EXIF
/// `orientation`. The turn is done by Core Animation on ImageIO's own image, so no rotated
/// full-size copy is rendered (NSImage's rotated drawing made one, and its 183 MB per 48 MP
/// photo stayed in the process after the window closed).
fn oriented_view(
    image: &CGImage,
    orientation: u8,
    shown: (f64, f64),
    mtm: MainThreadMarker,
) -> Retained<NSView> {
    let (sw, sh) = (
        CGImage::width(Some(image)) as f64,
        CGImage::height(Some(image)) as f64,
    );
    let view = NSView::initWithFrame(NSView::alloc(mtm), rect(shown.0, shown.1));
    let root = CALayer::new();
    let pic = CALayer::new();
    pic.setBounds(CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(sw, sh)));
    pic.setPosition(CGPoint::new(shown.0 / 2.0, shown.1 / 2.0));
    pic.setAffineTransform(exif_transform(orientation));
    // SAFETY: a CGImage is a valid layer `contents` object (CF types are Objective-C objects).
    unsafe { pic.setContents(Some(&*(image as *const CGImage).cast::<AnyObject>())) };
    root.addSublayer(&pic);
    // Layer-hosting: AppKit leaves the sublayer and its transform alone.
    view.setLayer(Some(&root));
    view.setWantsLayer(true);
    view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewNotSizable);
    view
}

/// An NSImage created on a background queue and only read afterwards on the main thread.
struct Handoff(Retained<NSImage>);
// SAFETY: NSImage is safe to create off the main thread and then hand over (as
// crates/app/src/ui/thumbnails.rs does); it is not mutated after creation.
unsafe impl Send for Handoff {}

/// A renderer that gave up and handed the file to another one.
struct Delegated {
    inner: Box<dyn Prepared>,
    to: &'static str,
}

impl Prepared for Delegated {
    fn facts(&self) -> Facts {
        self.inner.facts()
    }
    fn into_view(self: Box<Self>, mtm: MainThreadMarker) -> Retained<NSView> {
        self.inner.into_view(mtm)
    }
    fn renderer(&self) -> Option<&'static str> {
        Some(self.to)
    }
}

pub(crate) fn to_quicklook(req: &Request, cancel: &Cancel) -> Result<Box<dyn Prepared>, Error> {
    let inner = QuickLook.prepare(req, cancel)?;
    Ok(Box::new(Delegated {
        inner,
        to: QuickLook.name(),
    }))
}

// ---- Quick Look thumbnail (shared by quicklook and office panes) ----

/// Ask Quick Look for the best representation (thumbnail, else icon) and wait for it.
/// `Ok(None)` on failure or timeout; `Err(Cancelled)` when `cancel` is set while waiting.
fn ql_thumbnail(
    path: &Path,
    size: (f64, f64),
    cancel: &Cancel,
) -> Result<Option<CFRetained<CGImage>>, Error> {
    let (tx, rx) = mpsc::channel::<Option<CFRetained<CGImage>>>();
    // SAFETY: valid file URL and size.
    let req = unsafe {
        QLThumbnailGenerationRequest::initWithFileAtURL_size_scale_representationTypes(
            QLThumbnailGenerationRequest::alloc(),
            &ns_url(path),
            NSSize::new(size.0.max(16.0), size.1.max(16.0)),
            SCALE,
            QLThumbnailGenerationRequestRepresentationTypes::All,
        )
    };
    let handler = RcBlock::new(
        move |rep: *mut QLThumbnailRepresentation, _: *mut NSError| {
            let img = if rep.is_null() {
                None
            } else {
                // SAFETY: Quick Look passes a valid representation for the duration of the call.
                let cg = unsafe { (*rep).CGImage() };
                Some(CFRetained::from(&*cg))
            };
            let _ = tx.send(img); // the receiver may have timed out
        },
    );
    // SAFETY: the shared generator is thread-safe; the handler is a valid block.
    let generator = unsafe { QLThumbnailGenerator::sharedGenerator() };
    unsafe { generator.generateBestRepresentationForRequest_completionHandler(&req, &handler) };
    let deadline = Instant::now() + QL_TIMEOUT;
    loop {
        if cancel.load(Ordering::Relaxed) {
            // SAFETY: cancelling our own request.
            unsafe { generator.cancelRequest(&req) };
            return Err(Error::Cancelled);
        }
        match rx.recv_timeout(QL_POLL) {
            Ok(img) => return Ok(img),
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => {}
            Err(_) => {
                // SAFETY: cancelling our own request.
                unsafe { generator.cancelRequest(&req) };
                return Ok(None);
            }
        }
    }
}

/// A Quick Look thumbnail (or the Office renderer's page 1), or the file icon when there is
/// none.
struct Thumbnail {
    image: Option<CFRetained<CGImage>>,
    path: PathBuf,
    size: (f64, f64),
    facts: Facts,
}

impl Prepared for Thumbnail {
    fn facts(&self) -> Facts {
        self.facts.clone()
    }
    fn into_view(self: Box<Self>, mtm: MainThreadMarker) -> Retained<NSView> {
        let img = match &self.image {
            Some(cg) => retina_image(cg),
            None => icon(&self.path),
        };
        let iv = image_view(&img, self.size, mtm);
        iv.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        Retained::into_super(Retained::into_super(iv))
    }
}

fn thumbnail(req: &Request, cancel: &Cancel) -> Result<Box<dyn Prepared>, Error> {
    Ok(Box::new(Thumbnail {
        image: ql_thumbnail(&req.path, req.size, cancel)?,
        path: req.path.clone(),
        size: req.size,
        facts: Facts::default(),
    }))
}

/// The full Quick Look preview of a file.
pub(crate) fn ql_preview_view(
    path: &Path,
    size: (f64, f64),
    mtm: MainThreadMarker,
) -> Retained<QLPreviewView> {
    // SAFETY: standard Quick Look preview view.
    let v = unsafe {
        QLPreviewView::initWithFrame_style(
            QLPreviewView::alloc(mtm),
            rect(size.0, size.1),
            QLPreviewViewStyle::Normal,
        )
    }
    .expect("QLPreviewView");
    let url = ns_url(path);
    // SAFETY: NSURL conforms to QLPreviewItem; the view retains the item.
    unsafe { v.setPreviewItem(Some(ProtocolObject::<dyn QLPreviewItem>::from_ref(&*url))) };
    v.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    v
}

struct QlViewer {
    path: PathBuf,
    size: (f64, f64),
}

impl Prepared for QlViewer {
    fn facts(&self) -> Facts {
        Facts::default()
    }
    fn into_view(self: Box<Self>, mtm: MainThreadMarker) -> Retained<NSView> {
        Retained::into_super(ql_preview_view(&self.path, self.size, mtm))
    }
}

/// Fallback for every kind: Quick Look thumbnail (else file icon) in the pane, QLPreviewView in
/// the viewer.
pub struct QuickLook;

impl Renderer for QuickLook {
    fn name(&self) -> &'static str {
        "quicklook"
    }
    fn supports(&self, _: &preview::Kind, _: Purpose) -> bool {
        true
    }
    fn prepare(&self, req: &Request, cancel: &Cancel) -> Result<Box<dyn Prepared>, Error> {
        check(cancel)?;
        match req.purpose {
            Purpose::Pane => thumbnail(req, cancel),
            Purpose::Viewer => Ok(Box::new(QlViewer {
                path: req.path.clone(),
                size: req.size,
            })),
        }
    }
}

// ---- image ----

struct Bitmap {
    pixels: Pixels,
    /// Pixel size as displayed (EXIF rotation applied).
    dims: (f64, f64),
    facts: Facts,
    purpose: Purpose,
    size: (f64, f64),
}

enum Pixels {
    /// Pane thumbnails and oversized viewer images: a decoded (downscaled, rotated) bitmap.
    Decoded(CFRetained<CGImage>),
    /// Viewer, single-frame image: ImageIO's own image for the file (stored pixels, not
    /// rotated) and its EXIF orientation (1–8), applied by the view. The thumbnail
    /// API's re-rendered copy made Core Animation render another full-size copy when shown,
    /// and CoreGraphics kept that memory after the window closed (+183 MB per 48 MP JPEG
    /// opened and closed); ImageIO's image is shown without it (48 MP JPEG: 121 MB peak, back
    /// to the baseline after closing).
    Source {
        image: CFRetained<CGImage>,
        orientation: u8,
    },
    /// Viewer, animated image: loaded by NSImage on the main thread so NSImageView animates it.
    File(PathBuf),
}

impl Prepared for Bitmap {
    fn facts(&self) -> Facts {
        self.facts.clone()
    }
    fn into_view(self: Box<Self>, mtm: MainThreadMarker) -> Retained<NSView> {
        let (mut w, mut h) = self.dims;
        let img = match &self.pixels {
            Pixels::Decoded(cg) if self.purpose == Purpose::Pane => {
                let iv = image_view(&retina_image(cg), self.size, mtm);
                // Decoded at the pane's size: grow with the pane when it is widened. (A picture
                // smaller than the pane stays at its own size.)
                if w.max(h) >= 0.9 * self.size.0.max(self.size.1) * SCALE {
                    iv.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
                }
                return Retained::into_super(Retained::into_super(iv));
            }
            Pixels::Source { image, orientation } if *orientation != 1 => {
                let v = oriented_view(image, *orientation, (w, h), mtm);
                return zoomable(&v, NSSize::new(w, h), self.size, 1.0, mtm);
            }
            Pixels::Decoded(cg) | Pixels::Source { image: cg, .. } => ns_image(cg, None),
            Pixels::File(p) => {
                match NSImage::initWithContentsOfURL(NSImage::alloc(), &ns_url(p)) {
                    Some(img) => img,
                    // Unreadable by NSImage after all: a decoded copy (rare).
                    None => match decode_file(p, VIEWER_MAX_PX, usize::MAX) {
                        Some((cg, _)) => {
                            (w, h) = (
                                CGImage::width(Some(&cg)) as f64,
                                CGImage::height(Some(&cg)) as f64,
                            );
                            ns_image(&cg, None)
                        }
                        None => icon(p),
                    },
                }
            }
        };
        let iv = image_view(&img, (w, h), mtm);
        iv.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        if matches!(self.pixels, Pixels::File(_)) {
            iv.setAnimates(true);
        }
        iv.setAutoresizingMask(NSAutoresizingMaskOptions::ViewNotSizable);
        zoomable(&iv, NSSize::new(w, h), self.size, 1.0, mtm)
    }
}

fn image_facts(props: &NSDictionary<NSString, AnyObject>) -> Facts {
    let mut facts = Vec::new();
    if let (Some(w), Some(h)) = (number(props, "PixelWidth"), number(props, "PixelHeight")) {
        // EXIF orientations 5–8 rotate by 90°: report the size as displayed.
        let rotated = number(props, "Orientation").is_some_and(|o| (5.0..=8.0).contains(&o));
        let (w, h) = if rotated { (h, w) } else { (w, h) };
        facts.push(("Dimensions".into(), dims(w, h)));
    }
    if let Some(p) = string(props, "ProfileName") {
        facts.push(("Color profile".into(), p));
    }
    if let Some(m) = sub_dict(props, "{TIFF}").and_then(|t| string(&t, "Model")) {
        facts.push(("Camera".into(), m));
    }
    Facts(facts)
}

/// A downscaled (and EXIF-rotated) decode of frame 0, at most `max_px` on its longest side.
pub(crate) fn decode(src: &CGImageSource, max_px: f64) -> Option<CFRetained<CGImage>> {
    // SAFETY: reading ImageIO's immutable key constants.
    let keys: [&CFString; 4] = unsafe {
        [
            kCGImageSourceCreateThumbnailFromImageAlways,
            kCGImageSourceCreateThumbnailWithTransform,
            kCGImageSourceShouldCacheImmediately,
            kCGImageSourceThumbnailMaxPixelSize,
        ]
    };
    let max = CFNumber::new_f64(max_px.max(1.0).round());
    let yes: &CFType = CFBoolean::new(true);
    let values: [&CFType; 4] = [yes, yes, yes, &max];
    let opts = CFDictionary::<CFString, CFType>::from_slices(&keys, &values);
    // SAFETY: valid source, index 0 and an options dictionary of ImageIO keys.
    unsafe { src.thumbnail_at_index(0, Some(opts.as_ref())) }
}

/// Frame 0 at full size as ImageIO's own image (no EXIF rotation), decoded right away.
fn source_image(src: &CGImageSource) -> Option<CFRetained<CGImage>> {
    // SAFETY: reading an ImageIO key constant.
    let keys: [&CFString; 1] = [unsafe { kCGImageSourceShouldCacheImmediately }];
    let values: [&CFType; 1] = [CFBoolean::new(true)];
    let opts = CFDictionary::<CFString, CFType>::from_slices(&keys, &values);
    // SAFETY: valid source, index 0 and an options dictionary of ImageIO keys.
    unsafe { src.image_at_index(0, Some(opts.as_ref())) }
}

/// A local image file decoded (EXIF-rotated) to at most `max_px` on its longest side, plus its
/// full pixel size. Thread-safe; `None` for anything that is not a readable regular image file,
/// or whose decoded RGBA bitmap would exceed `max_bytes` (checked before decoding).
pub(crate) fn decode_file(
    path: &Path,
    max_px: f64,
    max_bytes: usize,
) -> Option<(CFRetained<CGImage>, NSSize)> {
    // A FIFO or device would block the read.
    if !std::fs::metadata(path).is_ok_and(|m| m.is_file()) {
        return None;
    }
    let url = cf_url(path).ok()?;
    // SAFETY: valid URL, no options.
    let src = unsafe { CGImageSource::with_url(&url, None) }?;
    // SAFETY: valid source and index.
    let props = unsafe { src.properties_at_index(0, None) }?;
    let props = bridged(&props);
    let (w, h) = (number(props, "PixelWidth")?, number(props, "PixelHeight")?);
    let rotated = number(props, "Orientation").is_some_and(|o| (5.0..=8.0).contains(&o));
    let (w, h) = if rotated { (h, w) } else { (w, h) };
    let scale = (max_px / w.max(h)).min(1.0);
    let estimate = (w * scale).ceil() * (h * scale).ceil() * 4.0;
    if estimate > max_bytes as f64 {
        return None;
    }
    let image = decode(&src, max_px.min(w.max(h)))?;
    Some((image, NSSize::new(w, h)))
}

pub struct Image;

impl Renderer for Image {
    fn name(&self) -> &'static str {
        "image"
    }
    fn supports(&self, kind: &preview::Kind, _: Purpose) -> bool {
        matches!(kind, preview::Kind::Image)
    }
    fn prepare(&self, req: &Request, cancel: &Cancel) -> Result<Box<dyn Prepared>, Error> {
        check(cancel)?;
        let url = cf_url(&req.path)?;
        // SAFETY: valid URL, no options.
        let Some(src) = (unsafe { CGImageSource::with_url(&url, None) }) else {
            return to_quicklook(req, cancel);
        };
        // SAFETY: valid source and index.
        let props = unsafe { src.properties_at_index(0, None) };
        let Some(props) = props else {
            return to_quicklook(req, cancel);
        };
        let props = bridged(&props);
        let facts = image_facts(props);
        let native = number(props, "PixelWidth")
            .unwrap_or(0.0)
            .max(number(props, "PixelHeight").unwrap_or(0.0));
        let bitmap = |pixels, dims| -> Result<Box<dyn Prepared>, Error> {
            check(cancel)?;
            Ok(Box::new(Bitmap {
                pixels,
                dims,
                facts: facts.clone(),
                purpose: req.purpose,
                size: req.size,
            }))
        };
        let (w, h) = (
            number(props, "PixelWidth").unwrap_or(0.0),
            number(props, "PixelHeight").unwrap_or(0.0),
        );
        // Only a file ImageIO reports complete takes the direct paths: a truncated or corrupt
        // one would still give an image (gray or blank where data is missing); the decode path
        // below fails on it and hands the file to Quick Look instead.
        // SAFETY: valid source and index.
        let complete = unsafe { src.status_at_index(0) } == CGImageSourceStatus::StatusComplete;
        if req.purpose == Purpose::Viewer
            && w > 0.0
            && h > 0.0
            && native <= VIEWER_MAX_PX
            && complete
        {
            let orientation = number(props, "Orientation")
                .filter(|o| (1.0..=8.0).contains(o))
                .unwrap_or(1.0) as u8;
            let dims = if orientation >= 5 { (h, w) } else { (w, h) };
            // SAFETY: valid source.
            let frames = unsafe { src.count() };
            // NSImage only reads the header here; a small decode now (cheap: JPEG scales while
            // decoding) makes sure there is image data, as the decode path below would.
            if frames > 1 && decode(&src, PROBE_PX).is_some() {
                return bitmap(Pixels::File(req.path.clone()), dims);
            }
            check(cancel)?;
            if frames == 1
                && let Some(image) = source_image(&src)
            {
                return bitmap(Pixels::Source { image, orientation }, dims);
            }
        }
        let max_px = match req.purpose {
            Purpose::Pane => req.size.0.max(req.size.1) * SCALE,
            Purpose::Viewer => VIEWER_MAX_PX,
        };
        let max_px = if native > 0.0 {
            max_px.min(native)
        } else {
            max_px
        };
        check(cancel)?;
        let Some(image) = decode(&src, max_px) else {
            return to_quicklook(req, cancel);
        };
        let dims = (
            CGImage::width(Some(&image)) as f64,
            CGImage::height(Some(&image)) as f64,
        );
        bitmap(Pixels::Decoded(image), dims)
    }
}

// ---- SVG ----

struct Vector {
    image: Handoff,
    purpose: Purpose,
    size: (f64, f64),
}

impl Prepared for Vector {
    fn facts(&self) -> Facts {
        let s = self.image.0.size();
        Facts(vec![("Dimensions".into(), dims(s.width, s.height))])
    }
    fn into_view(self: Box<Self>, mtm: MainThreadMarker) -> Retained<NSView> {
        let img = self.image.0;
        let iv = image_view(&img, self.size, mtm);
        iv.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        match self.purpose {
            Purpose::Pane => Retained::into_super(Retained::into_super(iv)),
            Purpose::Viewer => {
                // Vector art: drawn at a size that fills the viewport, and free to grow with
                // the window (it stays sharp).
                let s = img.size();
                let fit = (self.size.0 / s.width).min(self.size.1 / s.height).max(1.0);
                let content = NSSize::new(s.width * fit, s.height * fit);
                iv.setAutoresizingMask(NSAutoresizingMaskOptions::ViewNotSizable);
                zoomable(&iv, content, self.size, MAX_ZOOM, mtm)
            }
        }
    }
}

pub struct Svg;

impl Renderer for Svg {
    fn name(&self) -> &'static str {
        "svg"
    }
    fn supports(&self, kind: &preview::Kind, _: Purpose) -> bool {
        matches!(kind, preview::Kind::Svg)
    }
    fn prepare(&self, req: &Request, cancel: &Cancel) -> Result<Box<dyn Prepared>, Error> {
        check(cancel)?;
        let image = NSImage::initWithContentsOfURL(NSImage::alloc(), &ns_url(&req.path));
        match image {
            Some(img) if img.size().width > 0.0 && img.size().height > 0.0 => {
                Ok(Box::new(Vector {
                    image: Handoff(img),
                    purpose: req.purpose,
                    size: req.size,
                }))
            }
            _ => to_quicklook(req, cancel),
        }
    }
}

// ---- PDF ----

fn pdf_info_string(info: *mut CGPDFDictionary, key: &std::ffi::CStr) -> Option<String> {
    if info.is_null() {
        return None;
    }
    let mut s: CGPDFStringRef = std::ptr::null_mut();
    // SAFETY: valid dictionary pointer from the document and a NUL-terminated key.
    let found =
        unsafe { CGPDFDictionary::string(info, std::ptr::NonNull::from(key).cast(), &mut s) };
    if !found || s.is_null() {
        return None;
    }
    // SAFETY: `s` was returned by the dictionary and lives as long as the document.
    let text = unsafe { CGPDFString::text_string(s) }?.to_string();
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// Page 1 rendered `width_px` wide on white.
fn render_page(page: &CGPDFPage, width_px: f64) -> Option<CFRetained<CGImage>> {
    let b = CGPDFPage::box_rect(Some(page), CGPDFBox::CropBox);
    let quarter = CGPDFPage::rotation_angle(Some(page)).rem_euclid(180) == 90;
    let (bw, bh) = if quarter {
        (b.size.height, b.size.width)
    } else {
        (b.size.width, b.size.height)
    };
    if bw <= 0.0 || bh <= 0.0 {
        return None;
    }
    let w = width_px.max(1.0).round();
    // Very tall pages are clipped rather than allocating huge bitmaps.
    let h = (w * bh / bw).min(w * 4.0).max(1.0).round();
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
    let full = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w, h));
    CGContext::set_rgb_fill_color(Some(&ctx), 1.0, 1.0, 1.0, 1.0);
    CGContext::fill_rect(Some(&ctx), full);
    // `drawing_transform` only ever scales down, so scale to the bitmap width ourselves and ask
    // it for a 1:1 fit (it still handles rotation and the box origin). Anchored at the top.
    let scale = w / bw;
    CGContext::scale_ctm(Some(&ctx), scale, scale);
    let dest = CGRect::new(CGPoint::new(0.0, h / scale - bh), CGSize::new(bw, bh));
    let t = CGPDFPage::drawing_transform(Some(page), CGPDFBox::CropBox, dest, 0, true);
    CGContext::concat_ctm(Some(&ctx), t);
    CGContext::draw_pdf_page(Some(&ctx), Some(page));
    CGBitmapContextCreateImage(Some(&ctx))
}

struct Pdf {
    facts: Facts,
    /// Pane: page 1 (None when locked or unreadable → file icon).
    page: Option<CFRetained<CGImage>>,
    path: PathBuf,
    purpose: Purpose,
    size: (f64, f64),
}

impl Prepared for Pdf {
    fn facts(&self) -> Facts {
        self.facts.clone()
    }
    fn into_view(self: Box<Self>, mtm: MainThreadMarker) -> Retained<NSView> {
        match self.purpose {
            Purpose::Pane => {
                let img = match &self.page {
                    Some(cg) => retina_image(cg),
                    None => icon(&self.path),
                };
                let iv = image_view(&img, self.size, mtm);
                // Page 1 is drawn at the pane's width: grow with the pane when it is widened.
                iv.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
                Retained::into_super(Retained::into_super(iv))
            }
            Purpose::Viewer => pdf_viewer(&self.path, self.size, mtm),
        }
    }
}

const THUMB_SIDEBAR: f64 = 120.0;

fn pdf_viewer(path: &Path, size: (f64, f64), mtm: MainThreadMarker) -> Retained<NSView> {
    // SAFETY: PDFKit document from a file URL.
    let doc = unsafe { PDFDocument::initWithURL(PDFDocument::alloc(), &ns_url(path)) };
    pdf_viewer_doc(doc.as_deref(), size, mtm).0
}

/// A thumbnail strip beside a PDF view fitting pages to its width: the container, the PDF view
/// and the thumbnail view.
pub(crate) fn pdf_viewer_doc(
    doc: Option<&PDFDocument>,
    size: (f64, f64),
    mtm: MainThreadMarker,
) -> (Retained<NSView>, Retained<PDFView>, Retained<PDFThumbnailView>) {
    let (w, h) = size;
    let container = NSView::initWithFrame(NSView::alloc(mtm), rect(w, h));
    let side = THUMB_SIDEBAR.min(w / 3.0);
    // SAFETY: standard PDFKit view setup on the main thread.
    let (pdf, thumbs) = unsafe {
        let pdf = PDFView::initWithFrame(
            PDFView::alloc(mtm),
            NSRect::new(NSPoint::new(side, 0.0), NSSize::new(w - side, h)),
        );
        if let Some(doc) = doc {
            pdf.setDocument(Some(doc));
        }
        pdf.setAutoScales(true);
        pdf.setDisplayMode(PDFDisplayMode::SinglePageContinuous);
        pdf.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        let thumbs = PDFThumbnailView::initWithFrame(PDFThumbnailView::alloc(mtm), rect(side, h));
        thumbs.setPDFView(Some(&pdf));
        thumbs.setThumbnailSize(NSSize::new(side - 24.0, side - 24.0));
        thumbs.setAutoresizingMask(NSAutoresizingMaskOptions::ViewHeightSizable);
        container.addSubview(&thumbs);
        container.addSubview(&pdf);
        (pdf, thumbs)
    };
    container.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    (container, pdf, thumbs)
}

pub struct PdfRenderer;

impl Renderer for PdfRenderer {
    fn name(&self) -> &'static str {
        "pdf"
    }
    fn supports(&self, kind: &preview::Kind, _: Purpose) -> bool {
        matches!(kind, preview::Kind::Pdf)
    }
    fn prepare(&self, req: &Request, cancel: &Cancel) -> Result<Box<dyn Prepared>, Error> {
        check(cancel)?;
        let url = cf_url(&req.path)?;
        let doc = CGPDFDocument::with_url(Some(&url))
            .filter(|d| CGPDFDocument::number_of_pages(Some(d)) > 0);
        let Some(doc) = doc else {
            // Corrupt or empty: let Quick Look try, else the file icon.
            return to_quicklook(req, cancel);
        };
        let unlocked = CGPDFDocument::is_unlocked(Some(&doc));
        let mut facts = vec![(
            "Pages".to_string(),
            CGPDFDocument::number_of_pages(Some(&doc)).to_string(),
        )];
        if unlocked {
            let info = CGPDFDocument::info(Some(&doc));
            if let Some(t) = pdf_info_string(info, c"Title") {
                facts.push(("Title".into(), t));
            }
            if let Some(a) = pdf_info_string(info, c"Author") {
                facts.push(("Author".into(), a));
            }
        }
        check(cancel)?;
        let page = match req.purpose {
            Purpose::Pane if unlocked => {
                CGPDFDocument::page(Some(&doc), 1).and_then(|p| render_page(&p, req.size.0 * SCALE))
            }
            _ => None,
        };
        check(cancel)?;
        Ok(Box::new(Pdf {
            facts: Facts(facts),
            page,
            path: req.path.clone(),
            purpose: req.purpose,
            size: req.size,
        }))
    }
}

// ---- media ----

fn fourcc(code: u32) -> String {
    let named = match &code.to_be_bytes() {
        b"avc1" | b"avc3" => "H.264",
        b"hvc1" | b"hev1" => "HEVC",
        b"av01" => "AV1",
        b"vp09" => "VP9",
        b"apcn" | b"apch" | b"apcs" | b"apco" | b"ap4h" | b"ap4x" => "ProRes",
        b"mp4v" => "MPEG-4",
        b"jpeg" => "Motion JPEG",
        b"aac " => "AAC",
        b"lpcm" => "PCM",
        b".mp3" => "MP3",
        b"alac" => "Apple Lossless",
        b"flac" => "FLAC",
        b"opus" => "Opus",
        b"ac-3" => "AC-3",
        b"ec-3" => "E-AC-3",
        _ => "",
    };
    if !named.is_empty() {
        return named.into();
    }
    String::from_utf8_lossy(&code.to_be_bytes())
        .trim()
        .to_string()
}

fn first_codec(track: &objc2_av_foundation::AVAssetTrack) -> Option<String> {
    // SAFETY: format descriptions are CMFormatDescription objects (CF types bridged as ids).
    let descs = unsafe { track.formatDescriptions() };
    let first = descs.firstObject()?;
    let desc: &CMFormatDescription = unsafe { &*(Retained::as_ptr(&first).cast()) };
    // SAFETY: valid format description.
    let code = unsafe { desc.media_sub_type() };
    let s = fourcc(code);
    (!s.is_empty()).then_some(s)
}

struct Media {
    facts: Facts,
    poster: Option<CFRetained<CGImage>>,
    path: PathBuf,
    purpose: Purpose,
    size: (f64, f64),
}

impl Prepared for Media {
    fn facts(&self) -> Facts {
        self.facts.clone()
    }
    fn into_view(self: Box<Self>, mtm: MainThreadMarker) -> Retained<NSView> {
        let url = ns_url(&self.path);
        match self.purpose {
            Purpose::Viewer => {
                let pv = player_view(rect(self.size.0, self.size.1), mtm);
                // SAFETY: a player for a local file URL; not started until the user presses Play.
                unsafe { pv.setPlayer(Some(&AVPlayer::playerWithURL(&url, mtm))) };
                Retained::into_super(pv)
            }
            Purpose::Pane => {
                let poster = match &self.poster {
                    Some(cg) => retina_image(cg),
                    None => icon(&self.path),
                };
                Retained::into_super(MediaPane::new(mtm, url, &poster, self.size))
            }
        }
    }
}

fn player_view(frame: NSRect, mtm: MainThreadMarker) -> Retained<AVPlayerView> {
    // SAFETY: plain NSView initialiser.
    let pv = unsafe { AVPlayerView::initWithFrame(AVPlayerView::alloc(mtm), frame) };
    pv.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    pv
}

pub struct MediaPaneIvars {
    url: Retained<NSURL>,
    /// Poster and Play button; removed once playback starts.
    idle: RefCell<Vec<Retained<NSView>>>,
}

define_class!(
    /// Pane media view: a poster frame and a Play button; the AVPlayer is created on Play.
    // SAFETY: NSView has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "FerriteMediaPane"]
    #[ivars = MediaPaneIvars]
    pub struct MediaPane;

    unsafe impl NSObjectProtocol for MediaPane {}

    impl MediaPane {
        #[unsafe(method(play:))]
        fn play(&self, _sender: Option<&AnyObject>) {
            let mtm = self.mtm();
            for v in self.ivars().idle.borrow_mut().drain(..) {
                v.removeFromSuperview();
            }
            let pv = player_view(self.bounds(), mtm);
            let player = unsafe { AVPlayer::playerWithURL(&self.ivars().url, mtm) };
            // SAFETY: attaching and starting a player created for this view.
            unsafe {
                pv.setPlayer(Some(&player));
                player.play();
            }
            self.addSubview(&pv);
        }
    }
);

impl MediaPane {
    fn new(
        mtm: MainThreadMarker,
        url: Retained<NSURL>,
        poster: &NSImage,
        size: (f64, f64),
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(MediaPaneIvars {
            url,
            idle: RefCell::new(Vec::new()),
        });
        // SAFETY: NSView's designated initialiser.
        let this: Retained<Self> =
            unsafe { msg_send![super(this), initWithFrame: rect(size.0, size.1)] };
        this.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        let iv = image_view(poster, size, mtm);
        iv.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        // SAFETY: target is this view (outlives its own subview); action is defined above.
        let button = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str("Play"),
                Some(&this),
                Some(sel!(play:)),
                mtm,
            )
        };
        button.setBezelStyle(NSBezelStyle::Push);
        button.sizeToFit();
        let b = button.frame().size;
        button.setFrameOrigin(NSPoint::new(
            (size.0 - b.width) / 2.0,
            (size.1 - b.height) / 2.0,
        ));
        button.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewMinXMargin
                | NSAutoresizingMaskOptions::ViewMaxXMargin
                | NSAutoresizingMaskOptions::ViewMinYMargin
                | NSAutoresizingMaskOptions::ViewMaxYMargin,
        );
        this.addSubview(&iv);
        this.addSubview(&button);
        this.ivars().idle.borrow_mut().extend([
            Retained::into_super(Retained::into_super(iv)),
            Retained::into_super(Retained::into_super(button)),
        ]);
        this
    }
}

pub struct MediaRenderer;

impl Renderer for MediaRenderer {
    fn name(&self) -> &'static str {
        "media"
    }
    fn supports(&self, kind: &preview::Kind, _: Purpose) -> bool {
        matches!(kind, preview::Kind::Media)
    }
    #[allow(deprecated)] // synchronous AVAsset accessors are fine on a background queue
    fn prepare(&self, req: &Request, cancel: &Cancel) -> Result<Box<dyn Prepared>, Error> {
        check(cancel)?;
        let url = ns_url(&req.path);
        // SAFETY: AVFoundation assets are safe to inspect off the main thread.
        unsafe {
            let asset = AVURLAsset::URLAssetWithURL_options(&url, None);
            let secs = asset.duration().seconds();
            let mut facts = vec![("Duration".to_string(), clock(secs))];
            check(cancel)?;
            let video = AVMediaTypeVideo.and_then(|t| asset.tracksWithMediaType(t).firstObject());
            let audio = AVMediaTypeAudio.and_then(|t| asset.tracksWithMediaType(t).firstObject());
            if video.is_none() && audio.is_none() {
                // Not something AVFoundation can play (or a misdetected file).
                return to_quicklook(req, cancel);
            }
            let mut poster = None;
            if let Some(v) = &video {
                let n = v.naturalSize();
                let t = v.preferredTransform();
                let quarter = t.a.abs() < 0.5 && t.b.abs() > 0.5;
                let (w, h) = if quarter {
                    (n.height, n.width)
                } else {
                    (n.width, n.height)
                };
                if w > 0.0 && h > 0.0 {
                    facts.push(("Dimensions".into(), dims(w, h)));
                }
                if let Some(c) = first_codec(v) {
                    facts.push(("Codec".into(), c));
                }
                if req.purpose == Purpose::Pane {
                    check(cancel)?;
                    let generator = AVAssetImageGenerator::assetImageGeneratorWithAsset(&asset);
                    generator.setAppliesPreferredTrackTransform(true);
                    generator.setMaximumSize(CGSize::new(req.size.0 * SCALE, req.size.1 * SCALE));
                    // A frame a little in, so fade-ins don't give a black poster.
                    let at = if secs.is_finite() {
                        (secs * 0.1).min(1.0)
                    } else {
                        0.0
                    };
                    poster = generator
                        .copyCGImageAtTime_actualTime_error(
                            CMTime::with_seconds(at, 600),
                            std::ptr::null_mut(),
                        )
                        .ok()
                        .map(|cg| CFRetained::from(&*cg));
                }
            }
            if let Some(c) = audio.as_deref().and_then(first_codec) {
                let label = if video.is_some() { "Audio" } else { "Codec" };
                facts.push((label.into(), c));
            }
            check(cancel)?;
            Ok(Box::new(Media {
                facts: Facts(facts),
                poster,
                path: req.path.clone(),
                purpose: req.purpose,
                size: req.size,
            }))
        }
    }
}

// ---- Office ----

pub struct OfficeIvars {
    page: Retained<NSView>,
    reading: Retained<NSView>,
}

define_class!(
    /// Office viewer: Quick Look's page view, or (segment "Reading") the document rendered as
    /// Markdown.
    // SAFETY: NSView has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "FerriteOfficeViewer"]
    #[ivars = OfficeIvars]
    pub struct OfficeViewer;

    unsafe impl NSObjectProtocol for OfficeViewer {}

    impl OfficeViewer {
        #[unsafe(method(segmentChanged:))]
        fn segment_changed(&self, sender: &NSSegmentedControl) {
            let reading = sender.selectedSegment() == 1;
            self.ivars().page.setHidden(reading);
            self.ivars().reading.setHidden(!reading);
            // The viewer refreshes what its toolbar can do (zoom on Pages, not on Reading).
            // SAFETY: posting a notification on the main thread.
            unsafe {
                objc2_foundation::NSNotificationCenter::defaultCenter().postNotificationName_object(
                    &NSString::from_str(crate::CONTENT_CHANGED),
                    Some(self),
                )
            };
        }
    }
);

const SEGMENT_MARGIN: f64 = 8.0;

impl OfficeViewer {
    fn new(
        mtm: MainThreadMarker,
        page: Retained<NSView>,
        page_label: &str,
        reading: Option<crate::textview::Reading>,
        size: (f64, f64),
    ) -> Retained<Self> {
        let (w, h) = size;
        let has_reading = reading.is_some();
        let reading = crate::textview::reading_scroll(reading, size, mtm);
        reading.setHidden(true);
        reading.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        let this = Self::alloc(mtm).set_ivars(OfficeIvars {
            page,
            reading: Retained::into_super(reading),
        });
        // SAFETY: NSView's designated initialiser.
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: rect(w, h)] };
        this.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        let labels = NSArray::from_retained_slice(&[
            NSString::from_str(page_label),
            NSString::from_str("Reading"),
        ]);
        // SAFETY: target is this view (outlives its subview); action is defined above.
        let seg = unsafe {
            NSSegmentedControl::segmentedControlWithLabels_trackingMode_target_action(
                &labels,
                NSSegmentSwitchTracking::SelectOne,
                Some(&this),
                Some(sel!(segmentChanged:)),
                mtm,
            )
        };
        seg.setSelectedSegment(0);
        seg.sizeToFit();
        let s = seg.frame().size;
        // Hidden when there is no reading view (legacy .doc/.ppt/.xls, unreadable files).
        let content_h = if has_reading {
            seg.setFrameOrigin(NSPoint::new(
                (w - s.width) / 2.0,
                h - s.height - SEGMENT_MARGIN,
            ));
            h - s.height - 2.0 * SEGMENT_MARGIN
        } else {
            seg.setHidden(true);
            h
        };
        seg.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewMinXMargin
                | NSAutoresizingMaskOptions::ViewMaxXMargin
                | NSAutoresizingMaskOptions::ViewMinYMargin,
        );
        for v in [&this.ivars().page, &this.ivars().reading] {
            v.setFrame(rect(w, content_h.max(0.0)));
            this.addSubview(v);
        }
        this.addSubview(&seg);
        this
    }
}

/// The viewer's Office view: our own pages (Word, PowerPoint) or Quick Look's, and the
/// reading view.
struct OfficeView {
    /// First chunk of our own pages as PDF, and the job posting the rest.
    pages: Option<(Vec<u8>, crate::pages::JobHandle)>,
    /// The reading view, prepared off the main thread.
    reading: Option<crate::textview::Reading>,
    path: PathBuf,
    size: (f64, f64),
    facts: Facts,
}

impl Prepared for OfficeView {
    fn facts(&self) -> Facts {
        self.facts.clone()
    }
    fn into_view(self: Box<Self>, mtm: MainThreadMarker) -> Retained<NSView> {
        let (page, label) = match self.pages {
            Some((data, job)) => (
                crate::pages::pages_view(data, Some(&job), self.size, mtm),
                "Pages",
            ),
            None => (
                Retained::into_super(ql_preview_view(&self.path, self.size, mtm)),
                "Page",
            ),
        };
        Retained::into_super(OfficeViewer::new(mtm, page, label, self.reading, self.size))
    }
}

fn slide_facts(slides: Option<usize>) -> Facts {
    Facts(
        slides
            .map(|n| vec![("Slides".to_string(), n.to_string())])
            .unwrap_or_default(),
    )
}

/// Whether the file is cloud-only (its bytes are never read for the pane).
fn cloud_only(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| preview::is_dataless(path, &m))
}

pub struct Office;

impl Renderer for Office {
    fn name(&self) -> &'static str {
        "office"
    }
    fn supports(&self, kind: &preview::Kind, _: Purpose) -> bool {
        matches!(kind, preview::Kind::Office)
    }
    fn prepare(&self, req: &Request, cancel: &Cancel) -> Result<Box<dyn Prepared>, Error> {
        use crate::pages::{First, format_of, start, work};
        check(cancel)?;
        let format = format_of(&req.path);
        match req.purpose {
            Purpose::Pane => {
                if let Some(f) = format
                    && !cloud_only(&req.path)
                {
                    let width = req.size.0.max(16.0) * SCALE;
                    match start(cancel, work(req.path.clone(), f, Some(width)))
                        .and_then(|p| p.wait(cancel))
                    {
                        // Page 1 drawn at the pane's width (scaled up as the pane grows).
                        Ok((First::Image { image, slides }, _)) => {
                            return Ok(Box::new(Thumbnail {
                                image: Some(image),
                                path: req.path.clone(),
                                size: req.size,
                                facts: slide_facts(slides),
                            }));
                        }
                        Err(Error::Cancelled) => return Err(Error::Cancelled),
                        // Unreadable by our renderer: Quick Look's thumbnail.
                        _ => {
                            return Ok(Box::new(Delegated {
                                inner: thumbnail(req, cancel)?,
                                to: QuickLook.name(),
                            }));
                        }
                    }
                }
                thumbnail(req, cancel)
            }
            Purpose::Viewer => {
                // Pages render on their own thread while the reading view is prepared here.
                let job = match format {
                    Some(f) => Some(start(cancel, work(req.path.clone(), f, None))?),
                    None => None,
                };
                // Legacy formats are Unsupported; malformed files likewise get no reading view.
                let markdown = preview::office::office_reading_markdown(
                    &req.path,
                    Limits::VIEWER.markdown_bytes,
                    cancel,
                )
                .ok();
                check(cancel)?;
                let base = req.path.parent().unwrap_or(Path::new("/"));
                let reading = match markdown {
                    Some(t) => Some(crate::textview::Reading::prepare(
                        t, base, req.dark, req.size.0, cancel,
                    )?),
                    None => None,
                };
                check(cancel)?;
                let (pages, facts) = match job.map(|j| j.wait(cancel)) {
                    Some(Ok((First::Pdf { data, slides, .. }, id))) => {
                        (Some((data, id)), slide_facts(slides))
                    }
                    Some(Err(Error::Cancelled)) => return Err(Error::Cancelled),
                    // Not ours to draw, or unreadable: Quick Look's page view.
                    _ => (None, Facts::default()),
                };
                Ok(Box::new(OfficeView {
                    pages,
                    reading,
                    path: req.path.clone(),
                    size: req.size,
                    facts,
                }))
            }
        }
    }
}
