//! Apple-backed renderers. AppKit views must be built on the main thread, so this target has
//! `harness = false`: `main` creates an NSApplication that can never activate (Prohibited policy),
//! never orders a window front, and runs each check on the main thread.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBitmapImageRep, NSImageView, NSScrollView,
    NSSegmentedControl, NSView,
};
use objc2_core_foundation::{
    CFDictionary, CFNumber, CFString, CFType, CFURL, CGPoint, CGRect, CGSize,
};
use objc2_app_kit::NSImage;
use objc2_core_graphics::{
    CGBitmapContextCreate, CGImage, CGBitmapContextCreateImage, CGColorSpace, CGContext, CGImageAlphaInfo,
    CGPDFContextBeginPage, CGPDFContextClose, CGPDFContextCreateWithURL, CGPDFContextEndPage,
};
use objc2_foundation::MainThreadMarker;
use objc2_image_io::{CGImageDestination, kCGImagePropertyOrientation};
use preview::{Cancel, Kind};
use preview_ui::{Facts, Prepared, Purpose, Request, pick, prepare_guarded};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

fn live() -> Cancel {
    Arc::new(AtomicBool::new(false))
}

fn request(path: &Path, kind: Kind, purpose: Purpose, size: (f64, f64)) -> Request {
    Request {
        path: path.to_path_buf(),
        kind,
        purpose,
        size,
        dark: false,
    }
}

fn prepare(req: &Request) -> Box<dyn Prepared> {
    match prepare_guarded(pick(&req.kind, req.purpose), req, &live()) {
        Ok(p) => p,
        Err(e) => panic!("prepare failed for {}: {e:?}", req.path.display()),
    }
}

fn has(facts: &Facts, label: &str, value: &str) -> bool {
    facts.0.iter().any(|(l, v)| l == label && v == value)
}

fn cfurl(p: &Path) -> objc2_core_foundation::CFRetained<CFURL> {
    CFURL::from_file_path(p).expect("file url")
}

fn write_png(path: &Path, w: usize, h: usize) {
    write_image(path, w, h, "public.png", None);
}

/// Pixel layout of a generated test image.
#[derive(Clone, Copy)]
enum Layout {
    Rgb8,
    Cmyk8,
    Rgb16,
}

/// Quadrant colours of generated images: top-left, top-right, bottom-left, bottom-right.
const RED: [u8; 3] = [255, 0, 0];
const GREEN: [u8; 3] = [0, 255, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const YELLOW: [u8; 3] = [255, 255, 0];
const QUADRANTS: [[u8; 3]; 4] = [RED, GREEN, BLUE, YELLOW];

/// An image file of the given type, optionally tagged with an EXIF orientation (1–8).
fn write_image(path: &Path, w: usize, h: usize, uti: &str, orientation: Option<i32>) {
    write_image_as(path, w, h, uti, orientation, Layout::Rgb8);
}

/// Like `write_image`, in the given pixel layout. The stored pixels have a distinct colour in
/// each quadrant (`QUADRANTS`), so rotation and mirroring can be checked.
fn write_image_as(
    path: &Path,
    w: usize,
    h: usize,
    uti: &str,
    orientation: Option<i32>,
    layout: Layout,
) {
    let (cs, bpc, info) = match layout {
        Layout::Rgb8 => (
            CGColorSpace::new_device_rgb().unwrap(),
            8,
            CGImageAlphaInfo::PremultipliedLast.0,
        ),
        Layout::Cmyk8 => (
            CGColorSpace::new_device_cmyk().unwrap(),
            8,
            CGImageAlphaInfo::None.0,
        ),
        Layout::Rgb16 => (
            CGColorSpace::new_device_rgb().unwrap(),
            16,
            CGImageAlphaInfo::PremultipliedLast.0,
        ),
    };
    // SAFETY: null data lets CoreGraphics allocate; each layout is a supported bitmap format.
    let ctx = unsafe {
        CGBitmapContextCreate(std::ptr::null_mut(), w, h, bpc, 0, Some(&cs), info)
    }
    .unwrap();
    let (hw, hh) = (w as f64 / 2.0, h as f64 / 2.0);
    // CoreGraphics' origin is bottom-left: the top row of the image is at y = h.
    let origins = [(0.0, hh), (hw, hh), (0.0, 0.0), (hw, 0.0)];
    for (c, (x, y)) in QUADRANTS.iter().zip(origins) {
        let f = |v: u8| v as f64 / 255.0;
        match layout {
            Layout::Cmyk8 => CGContext::set_cmyk_fill_color(
                Some(&ctx),
                1.0 - f(c[0]),
                1.0 - f(c[1]),
                1.0 - f(c[2]),
                0.0,
                1.0,
            ),
            _ => CGContext::set_rgb_fill_color(Some(&ctx), f(c[0]), f(c[1]), f(c[2]), 1.0),
        }
        CGContext::fill_rect(
            Some(&ctx),
            CGRect::new(CGPoint::new(x, y), CGSize::new(hw, hh)),
        );
    }
    let img = CGBitmapContextCreateImage(Some(&ctx)).unwrap();
    // SAFETY: valid URL, UTI and count.
    unsafe {
        let dest =
            CGImageDestination::with_url(&cfurl(path), &CFString::from_str(uti), 1, None).unwrap();
        let props = orientation.map(|o| {
            let n = CFNumber::new_i32(o);
            CFDictionary::<CFString, CFType>::from_slices(&[kCGImagePropertyOrientation], &[&*n])
        });
        dest.add_image(&img, props.as_deref().map(|d| d.as_ref()));
        assert!(dest.finalize());
    }
}

fn write_pdf(path: &Path, pages: usize) {
    let mbox = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(612.0, 792.0));
    // SAFETY: valid URL and media box pointer.
    let ctx = unsafe { CGPDFContextCreateWithURL(Some(&cfurl(path)), &mbox, None) }.unwrap();
    for _ in 0..pages {
        // SAFETY: no page info dictionary.
        unsafe { CGPDFContextBeginPage(Some(&ctx), None) };
        CGContext::set_rgb_fill_color(Some(&ctx), 1.0, 0.0, 0.0, 1.0);
        CGContext::fill_rect(
            Some(&ctx),
            CGRect::new(CGPoint::new(100.0, 100.0), CGSize::new(200.0, 200.0)),
        );
        CGPDFContextEndPage(Some(&ctx));
    }
    CGPDFContextClose(Some(&ctx));
}

/// One US Letter page painted solid blue edge to edge.
fn write_solid_pdf(path: &Path) {
    let mbox = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(612.0, 792.0));
    // SAFETY: valid URL and media box pointer.
    let ctx = unsafe { CGPDFContextCreateWithURL(Some(&cfurl(path)), &mbox, None) }.unwrap();
    // SAFETY: no page info dictionary.
    unsafe { CGPDFContextBeginPage(Some(&ctx), None) };
    CGContext::set_rgb_fill_color(Some(&ctx), 0.0, 0.0, 1.0, 1.0);
    CGContext::fill_rect(Some(&ctx), mbox);
    CGPDFContextEndPage(Some(&ctx));
    CGPDFContextClose(Some(&ctx));
}

/// One second of 8 kHz mono 16-bit silence.
fn write_wav(path: &Path) {
    let rate = 8000u32;
    let data = vec![0u8; rate as usize * 2];
    let mut f = std::fs::File::create(path).unwrap();
    f.write_all(b"RIFF").unwrap();
    f.write_all(&(36 + data.len() as u32).to_le_bytes())
        .unwrap();
    f.write_all(b"WAVEfmt ").unwrap();
    f.write_all(&16u32.to_le_bytes()).unwrap();
    f.write_all(&1u16.to_le_bytes()).unwrap(); // PCM
    f.write_all(&1u16.to_le_bytes()).unwrap(); // mono
    f.write_all(&rate.to_le_bytes()).unwrap();
    f.write_all(&(rate * 2).to_le_bytes()).unwrap();
    f.write_all(&2u16.to_le_bytes()).unwrap();
    f.write_all(&16u16.to_le_bytes()).unwrap();
    f.write_all(b"data").unwrap();
    f.write_all(&(data.len() as u32).to_le_bytes()).unwrap();
    f.write_all(&data).unwrap();
}

fn write_docx(path: &Path) {
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let o = zip::write::SimpleFileOptions::default();
    let doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Hello reading view</w:t></w:r></w:p></w:body></w:document>"#;
    for (name, data) in [
        ("[Content_Types].xml", "<Types/>"),
        ("word/document.xml", doc),
    ] {
        w.start_file(name, o).unwrap();
        w.write_all(data.as_bytes()).unwrap();
    }
    std::fs::write(path, w.finish().unwrap().into_inner()).unwrap();
}

/// Every descendant of `v` (depth first, including `v`).
fn descendants(v: &Retained<NSView>) -> Vec<Retained<NSView>> {
    let mut out = vec![v.clone()];
    for s in v.subviews().iter() {
        out.extend(descendants(&s));
    }
    out
}

fn find<T: objc2::DowncastTarget>(v: &Retained<NSView>) -> Option<Retained<T>> {
    descendants(v).into_iter().find_map(|d| {
        let any: Retained<AnyObject> = d.into();
        any.downcast::<T>().ok()
    })
}

struct Dir(tempfile::TempDir);
impl Dir {
    fn new() -> Self {
        Dir(tempfile::tempdir().unwrap())
    }
    fn file(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }
}

// ---- brief tests ----

fn image_pane_is_downscaled(mtm: MainThreadMarker) {
    let d = Dir::new();
    let p = d.file("big.png");
    write_png(&p, 4000, 3000);
    let prepared = prepare(&request(&p, Kind::Image, Purpose::Pane, (300.0, 300.0)));
    let facts = prepared.facts();
    assert!(has(&facts, "Dimensions", "4000 × 3000"), "{facts:?}");
    let view = prepared.into_view(mtm);
    let iv = find::<NSImageView>(&view).expect("image view");
    let img = iv.image().expect("image");
    let reps = img.representations();
    let rep = reps.firstObject().expect("rep");
    let largest = rep.pixelsWide().max(rep.pixelsHigh());
    assert!(largest > 0 && largest <= 600, "largest side {largest}");
}

fn pdf_facts_pages(mtm: MainThreadMarker) {
    let d = Dir::new();
    let p = d.file("three.pdf");
    write_pdf(&p, 3);
    let prepared = prepare(&request(&p, Kind::Pdf, Purpose::Pane, (300.0, 300.0)));
    let facts = prepared.facts();
    assert!(has(&facts, "Pages", "3"), "{facts:?}");
    let view = prepared.into_view(mtm);
    let iv = find::<NSImageView>(&view).expect("page image");
    assert!(iv.image().is_some());
}

fn pdf_pane_fills_wide_pane(mtm: MainThreadMarker) {
    let d = Dir::new();
    let p = d.file("solid.pdf");
    write_solid_pdf(&p);
    let prepared = prepare(&request(&p, Kind::Pdf, Purpose::Pane, (400.0, 400.0)));
    let view = prepared.into_view(mtm);
    let iv = find::<NSImageView>(&view).expect("page image");
    let img = iv.image().expect("image");
    let rep = img
        .representations()
        .firstObject()
        .expect("rep")
        .downcast::<NSBitmapImageRep>()
        .expect("bitmap rep");
    assert_eq!(rep.pixelsWide(), 800, "rendered at pane width × 2");
    // The page must span the full width: no white margin column near the left edge.
    let c = rep.colorAtX_y(10, rep.pixelsHigh() / 2).expect("color");
    let c = c
        .colorUsingColorSpace(&objc2_app_kit::NSColorSpace::deviceRGBColorSpace())
        .unwrap();
    assert!(
        c.blueComponent() > 0.8 && c.redComponent() < 0.2,
        "pixel at x=10 is not page content: r{} g{} b{}",
        c.redComponent(),
        c.greenComponent(),
        c.blueComponent()
    );
}

fn pdf_corrupt_falls_back(mtm: MainThreadMarker) {
    let d = Dir::new();
    let p = d.file("broken.pdf");
    std::fs::write(&p, b"%PDF-1.7 garbage, no xref").unwrap();
    let prepared = prepare(&request(&p, Kind::Pdf, Purpose::Pane, (200.0, 200.0)));
    assert_eq!(prepared.renderer(), Some("quicklook"));
    let _ = prepared.into_view(mtm);
}

fn svg_falls_back(mtm: MainThreadMarker) {
    let d = Dir::new();
    let p = d.file("bad.svg");
    std::fs::write(&p, b"this is not <svg").unwrap();
    let prepared = prepare(&request(&p, Kind::Svg, Purpose::Pane, (200.0, 200.0)));
    assert_eq!(prepared.renderer(), Some("quicklook"));
    // The fallback still produces a view (thumbnail or file icon).
    let _ = prepared.into_view(mtm);
}

// ---- further coverage ----

fn svg_valid_uses_svg(mtm: MainThreadMarker) {
    let d = Dir::new();
    let p = d.file("ok.svg");
    std::fs::write(
        &p,
        br#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><rect width="40" height="20" fill="red"/></svg>"#,
    )
    .unwrap();
    let prepared = prepare(&request(&p, Kind::Svg, Purpose::Pane, (200.0, 200.0)));
    assert_eq!(prepared.renderer(), None);
    let facts = prepared.facts();
    assert!(has(&facts, "Dimensions", "40 × 20"), "{facts:?}");
    let view = prepared.into_view(mtm);
    assert!(find::<NSImageView>(&view).is_some());
}

fn image_viewer_zooms(mtm: MainThreadMarker) {
    let d = Dir::new();
    let p = d.file("small.png");
    write_png(&p, 64, 32);
    let prepared = prepare(&request(&p, Kind::Image, Purpose::Viewer, (800.0, 600.0)));
    let view = prepared.into_view(mtm);
    let sv = find::<NSScrollView>(&view).expect("scroll view");
    assert!(sv.allowsMagnification());
    assert_eq!(sv.minMagnification(), 0.1);
    assert_eq!(sv.maxMagnification(), 8.0);
    let iv = find::<NSImageView>(&view).expect("image view");
    let img = iv.image().expect("image");
    let rep = img.representations().firstObject().expect("rep");
    assert_eq!((rep.pixelsWide(), rep.pixelsHigh()), (64, 32));
}

/// The colours at the centres of the four quadrants of `img` as shown (top-left, top-right,
/// bottom-left, bottom-right), each snapped to the nearest of `QUADRANTS`.
fn shown_quadrants(img: &NSImage) -> [[u8; 3]; 4] {
    // SAFETY: no proposed rect, context or hints: the image's own best representation.
    let cg = unsafe { img.CGImageForProposedRect_context_hints(std::ptr::null_mut(), None, None) }
        .expect("cgimage");
    let (w, h) = (CGImage::width(Some(&cg)), CGImage::height(Some(&cg)));
    let all = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w as f64, h as f64));
    quadrants_of(w, h, |ctx| CGContext::draw_image(Some(ctx), all, Some(&cg)))
}

/// What the viewer's zoomable document view shows, by quadrant (see `shown_quadrants`): the
/// image view's image, or the view's layer tree rendered as it is composited.
fn shown_view_quadrants(doc: &Retained<NSView>) -> [[u8; 3]; 4] {
    if let Some(iv) = find::<NSImageView>(doc) {
        return shown_quadrants(&iv.image().expect("image"));
    }
    let layer = doc.layer().expect("layer-hosting view");
    let f = doc.frame().size;
    quadrants_of(f.width as usize, f.height as usize, |ctx| layer.renderInContext(ctx))
}

/// Draw with `paint` into a w × h RGBA bitmap and sample its quadrant centres.
fn quadrants_of(w: usize, h: usize, paint: impl FnOnce(&CGContext)) -> [[u8; 3]; 4] {
    let mut buf = vec![0u8; w * h * 4];
    let cs = CGColorSpace::new_device_rgb().unwrap();
    // SAFETY: `buf` holds w × h RGBA8 pixels and outlives the context.
    let ctx = unsafe {
        CGBitmapContextCreate(
            buf.as_mut_ptr().cast(),
            w,
            h,
            8,
            w * 4,
            Some(&cs),
            CGImageAlphaInfo::PremultipliedLast.0,
        )
    }
    .unwrap();
    paint(&ctx);
    drop(ctx);
    // Rows in `buf` run top to bottom.
    let at = |x: usize, y: usize| {
        let i = (y * w + x) * 4;
        let px = [buf[i], buf[i + 1], buf[i + 2]];
        let dist = |c: &[u8; 3]| -> i32 {
            (0..3).map(|k| (px[k] as i32 - c[k] as i32).pow(2)).sum()
        };
        *QUADRANTS.iter().min_by_key(|c| dist(c)).unwrap()
    };
    let (qx, qy) = (w / 4, h / 4);
    [at(qx, qy), at(w - qx, qy), at(qx, h - qy), at(w - qx, h - qy)]
}

/// The viewer's image view and its image for `p`.
fn viewer_image(p: &Path, mtm: MainThreadMarker) -> (Retained<NSImageView>, Facts) {
    let (doc, facts) = viewer_document(p, mtm);
    (find::<NSImageView>(&doc).expect("image view"), facts)
}

/// The document view of the viewer's zoomable scroll view for `p`.
fn viewer_document(p: &Path, mtm: MainThreadMarker) -> (Retained<NSView>, Facts) {
    let prepared = prepare(&request(p, Kind::Image, Purpose::Viewer, (900.0, 640.0)));
    let facts = prepared.facts();
    let view = prepared.into_view(mtm);
    let sv = find::<NSScrollView>(&view).expect("scroll view");
    (sv.documentView().expect("document view"), facts)
}

/// The viewer shows an upright photo at full size from ImageIO's own image (not a re-rendered
/// copy: drawing such a copy left a full-size bitmap behind per window closed), with its
/// pixels in place, for 8-bit RGB, CMYK and 16-bit images.
fn image_viewer_full_size(mtm: MainThreadMarker) {
    let d = Dir::new();
    for (name, uti, layout) in [
        ("rgb.jpg", "public.jpeg", Layout::Rgb8),
        ("cmyk.jpg", "public.jpeg", Layout::Cmyk8),
        ("deep.png", "public.png", Layout::Rgb16),
    ] {
        let p = d.file(name);
        write_image_as(&p, 3000, 2000, uti, None, layout);
        let (iv, facts) = viewer_image(&p, mtm);
        assert!(has(&facts, "Dimensions", "3000 × 2000"), "{name}: {facts:?}");
        assert_eq!(
            (iv.frame().size.width, iv.frame().size.height),
            (3000.0, 2000.0),
            "{name}"
        );
        let img = iv.image().expect("image");
        let rep = img.representations().firstObject().expect("rep");
        assert_eq!((rep.pixelsWide(), rep.pixelsHigh()), (3000, 2000), "{name}");
        assert_eq!(shown_quadrants(&img), QUADRANTS, "{name}");
    }
}

/// Every EXIF orientation (1–8) is shown turned and mirrored as the tag says: the stored
/// quadrants (red, green / blue, yellow) must land where the EXIF definition puts them.
fn image_viewer_applies_exif_orientation(mtm: MainThreadMarker) {
    let [r, g, b, y] = QUADRANTS;
    // Shown [top-left, top-right, bottom-left, bottom-right] for each orientation.
    let expected: [(i32, [[u8; 3]; 4]); 8] = [
        (1, [r, g, b, y]),
        (2, [g, r, y, b]), // mirrored left-right
        (3, [y, b, g, r]), // turned 180°
        (4, [b, y, r, g]), // mirrored top-bottom
        (5, [r, b, g, y]), // mirrored, turned 90° counter-clockwise (transpose)
        (6, [b, r, y, g]), // turned 90° clockwise
        (7, [y, g, b, r]), // mirrored, turned 90° clockwise (transverse)
        (8, [g, y, r, b]), // turned 90° counter-clockwise
    ];
    let d = Dir::new();
    for (o, want) in expected {
        let p = d.file(&format!("o{o}.jpg"));
        write_image(&p, 300, 200, "public.jpeg", Some(o));
        let (doc, facts) = viewer_document(&p, mtm);
        let turned = o >= 5;
        let (w, h) = if turned { (200, 300) } else { (300, 200) };
        assert!(has(&facts, "Dimensions", &format!("{w} × {h}")), "{o}: {facts:?}");
        assert_eq!(
            (doc.frame().size.width, doc.frame().size.height),
            (w as f64, h as f64),
            "orientation {o}"
        );
        assert_eq!(shown_view_quadrants(&doc), want, "orientation {o}");
    }
}

/// A JPEG whose header is intact but whose image data is missing (cut at the start-of-scan
/// marker) goes to Quick Look in the viewer, upright or tagged as rotated, as it did before the
/// viewer showed ImageIO's image directly.
fn image_viewer_without_data_falls_back(_mtm: MainThreadMarker) {
    let d = Dir::new();
    for o in [None, Some(6)] {
        let p = d.file(&format!("cut{o:?}.jpg"));
        write_image(&p, 1200, 800, "public.jpeg", o);
        let bytes = std::fs::read(&p).unwrap();
        // The image's own start of scan is the last one (an EXIF thumbnail may come first).
        let sos = bytes.windows(2).rposition(|b| b == [0xFF, 0xDA]).expect("start of scan");
        std::fs::write(&p, &bytes[..sos]).unwrap();
        let prepared = prepare(&request(&p, Kind::Image, Purpose::Viewer, (900.0, 640.0)));
        assert_eq!(prepared.renderer(), Some("quicklook"), "orientation {o:?}");
    }
}

fn pdf_viewer_builds(mtm: MainThreadMarker) {
    let d = Dir::new();
    let p = d.file("two.pdf");
    write_pdf(&p, 2);
    let prepared = prepare(&request(&p, Kind::Pdf, Purpose::Viewer, (800.0, 600.0)));
    assert!(has(&prepared.facts(), "Pages", "2"));
    let view = prepared.into_view(mtm);
    assert!(find::<objc2_pdf_kit::PDFView>(&view).is_some());
    assert!(find::<objc2_pdf_kit::PDFThumbnailView>(&view).is_some());
}

fn media_facts_and_poster(mtm: MainThreadMarker) {
    let d = Dir::new();
    let p = d.file("tone.wav");
    write_wav(&p);
    let prepared = prepare(&request(&p, Kind::Media, Purpose::Pane, (300.0, 300.0)));
    let facts = prepared.facts();
    assert!(has(&facts, "Duration", "0:01"), "{facts:?}");
    let view = prepared.into_view(mtm);
    // The pane does not create a player until Play is pressed.
    assert!(find::<objc2_av_kit::AVPlayerView>(&view).is_none());
    let viewer = prepare(&request(&p, Kind::Media, Purpose::Viewer, (800.0, 600.0)));
    let v = viewer.into_view(mtm);
    let pv = find::<objc2_av_kit::AVPlayerView>(&v).expect("player view");
    // SAFETY: plain getter.
    assert!(unsafe { pv.player() }.is_some());
}

fn media_junk_falls_back(mtm: MainThreadMarker) {
    let d = Dir::new();
    let p = d.file("junk.mp4");
    std::fs::write(&p, b"definitely not a movie").unwrap();
    let prepared = prepare(&request(&p, Kind::Media, Purpose::Pane, (200.0, 200.0)));
    assert_eq!(prepared.renderer(), Some("quicklook"));
    let _ = prepared.into_view(mtm);
}

fn office_viewer_segments(mtm: MainThreadMarker) {
    let d = Dir::new();
    let p = d.file("a.docx");
    write_docx(&p);
    let prepared = prepare(&request(&p, Kind::Office, Purpose::Viewer, (800.0, 600.0)));
    let view = prepared.into_view(mtm);
    let seg = find::<NSSegmentedControl>(&view).expect("segmented control");
    assert!(!seg.isHidden());
    assert_eq!(seg.segmentCount(), 2);
    let tv = find::<objc2_app_kit::NSTextView>(&view).expect("reading text");
    assert!(!tv.isEditable());
    assert!(tv.string().to_string().contains("Hello reading view"));

    // Legacy binary formats have no reading view: the control is hidden.
    let legacy = d.file("old.doc");
    std::fs::write(&legacy, [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]).unwrap();
    let prepared = prepare(&request(
        &legacy,
        Kind::Office,
        Purpose::Viewer,
        (800.0, 600.0),
    ));
    let view = prepared.into_view(mtm);
    let seg = find::<NSSegmentedControl>(&view).expect("segmented control");
    assert!(seg.isHidden());
}

fn quicklook_views(mtm: MainThreadMarker) {
    let d = Dir::new();
    let p = d.file("notes.bin");
    std::fs::write(&p, [0u8, 1, 2, 3]).unwrap();
    let pane = prepare(&request(&p, Kind::Binary, Purpose::Pane, (128.0, 128.0)));
    let v = pane.into_view(mtm);
    let iv = find::<NSImageView>(&v).expect("thumbnail or icon");
    assert!(iv.image().is_some());
    let viewer = prepare(&request(&p, Kind::Binary, Purpose::Viewer, (800.0, 600.0)));
    let v = viewer.into_view(mtm);
    assert!(find::<objc2_quick_look_ui::QLPreviewView>(&v).is_some());
}

fn main() {
    let mtm = MainThreadMarker::new().expect("harness = false: main runs on the main thread");
    // Never activates, never shows a Dock icon, never orders a window front.
    NSApplication::sharedApplication(mtm)
        .setActivationPolicy(NSApplicationActivationPolicy::Prohibited);

    type Check = fn(MainThreadMarker);
    let tests: &[(&str, Check)] = &[
        ("image_pane_is_downscaled", image_pane_is_downscaled),
        ("pdf_facts_pages", pdf_facts_pages),
        ("pdf_pane_fills_wide_pane", pdf_pane_fills_wide_pane),
        ("pdf_corrupt_falls_back", pdf_corrupt_falls_back),
        ("svg_falls_back", svg_falls_back),
        ("svg_valid_uses_svg", svg_valid_uses_svg),
        ("image_viewer_zooms", image_viewer_zooms),
        ("image_viewer_full_size", image_viewer_full_size),
        (
            "image_viewer_applies_exif_orientation",
            image_viewer_applies_exif_orientation,
        ),
        (
            "image_viewer_without_data_falls_back",
            image_viewer_without_data_falls_back,
        ),
        ("pdf_viewer_builds", pdf_viewer_builds),
        ("media_facts_and_poster", media_facts_and_poster),
        ("media_junk_falls_back", media_junk_falls_back),
        ("office_viewer_segments", office_viewer_segments),
        ("quicklook_views", quicklook_views),
    ];
    let filters: Vec<String> = std::env::args()
        .skip(1)
        .filter(|a| !a.starts_with('-'))
        .collect();
    let mut failed = Vec::new();
    let mut ran = 0;
    for (name, f) in tests {
        if !filters.is_empty() && !filters.iter().any(|fl| name.contains(fl.as_str())) {
            continue;
        }
        ran += 1;
        let ok = std::panic::catch_unwind(|| objc2::rc::autoreleasepool(|_| f(mtm))).is_ok();
        println!("test {name} ... {}", if ok { "ok" } else { "FAILED" });
        if !ok {
            failed.push(*name);
        }
    }
    println!(
        "\ntest result: {}. {} passed; {} failed",
        if failed.is_empty() { "ok" } else { "FAILED" },
        ran - failed.len(),
        failed.len()
    );
    if !failed.is_empty() {
        std::process::exit(1);
    }
}
