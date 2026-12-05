//! Word and PowerPoint drawn as pages: page counts, sizes and text on each page (read back with
//! PDFKit), the pane's page 1, the viewer's Pages tab filling in chunk by chunk, and hostile
//! input. `harness = false`: the viewer checks need the main thread (and run its run loop
//! briefly for the chunks); the app never activates and no window is shown.
//!
//! `FERRITE_PAGES_BENCH=<dir>` also times every .docx/.pptx in that folder (first page, all
//! pages).

use objc2::rc::Retained;
use objc2::AnyThread;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSImageView, NSSegmentedControl, NSView};
use objc2_core_graphics::CGImage;
use objc2_foundation::{MainThreadMarker, NSData, NSDate, NSRunLoop};
use objc2_pdf_kit::{PDFDisplayBox, PDFDocument, PDFView};
use preview::{Cancel, Kind};
use preview_ui::pages::{render_first_page, render_pdf};
use preview_ui::{Purpose, Request, pick, prepare_guarded};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

fn live() -> Cancel {
    Arc::new(AtomicBool::new(false))
}

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../preview/tests/data").join(name)
}

struct Pdf(Retained<PDFDocument>);

impl Pdf {
    fn new(bytes: &[u8]) -> Pdf {
        // SAFETY: PDFKit document from our own bytes.
        Pdf(unsafe { PDFDocument::initWithData(PDFDocument::alloc(), &NSData::with_bytes(bytes)) }.expect("a PDF"))
    }
    fn pages(&self) -> usize {
        // SAFETY: PDFKit getter.
        unsafe { self.0.pageCount() }
    }
    fn text(&self, i: usize) -> String {
        // SAFETY: PDFKit getters; `i` is in range.
        unsafe { self.0.pageAtIndex(i).and_then(|p| p.string()).map(|s| s.to_string()).unwrap_or_default() }
    }
    fn size(&self, i: usize) -> (f64, f64) {
        // SAFETY: PDFKit getters; `i` is in range.
        let r = unsafe { self.0.pageAtIndex(i).unwrap().boundsForBox(PDFDisplayBox::MediaBox) };
        (r.size.width, r.size.height)
    }
}

fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn docx_pages(_mtm: MainThreadMarker) {
    let (bytes, n) = render_pdf(&data("sample.docx"), &live()).unwrap();
    let pdf = Pdf::new(&bytes);
    assert_eq!(pdf.pages(), n);
    assert!((5..=12).contains(&n), "{n} pages");
    let (w, h) = pdf.size(0);
    assert!((w - 595.3).abs() < 0.5 && (h - 841.9).abs() < 0.5, "{w} × {h}");
    let p1 = norm(&pdf.text(0));
    assert!(p1.contains("Ferrite Sample Report") && p1.contains("Section 1: Findings"), "{p1}");
    assert!(p1.contains("Ferrite sample header"), "header on page 1: {p1}");
    assert!(p1.contains("Page 1"), "footer on page 1: {p1}");
    assert!(p1.contains("Header 0") && p1.contains("Row 1 col 2"), "table on page 1: {p1}");
    assert!(norm(&pdf.text(1)).contains("Page 2"));
    // The page break puts the appendix alone at the top of the last page.
    let last = norm(&pdf.text(n - 1));
    assert!(last.contains("Appendix after a page break"), "{last}");
    assert!(!norm(&pdf.text(n - 2)).contains("Appendix"));
    // Lists keep their markers.
    let all: String = (0..n).map(|i| pdf.text(i)).collect();
    assert!(all.contains("•") && all.contains("1.") && all.contains("2."));
}

fn pptx_slides(_mtm: MainThreadMarker) {
    let (bytes, n) = render_pdf(&data("sample.pptx"), &live()).unwrap();
    let pdf = Pdf::new(&bytes);
    assert_eq!(n, 5);
    let (w, h) = pdf.size(0);
    assert!((w - 960.0).abs() < 0.5 && (h - 540.0).abs() < 0.5, "{w} × {h}");
    let s = |i| norm(&pdf.text(i));
    assert!(s(0).contains("Ferrite Sample Deck") && s(0).contains("Generated test presentation"), "{}", s(0));
    assert!(s(1).contains("Slide 2: Bullets") && s(1).contains("Point 5"), "{}", s(1));
    assert!(s(2).contains("Solid fill box") && s(2).contains("Rounded"), "{}", s(2));
    assert!(s(3).contains("Big bold red") && s(3).contains("R3C2"), "{}", s(3));
    assert!(s(4).contains("Left column text") && s(4).contains("Right column text"), "{}", s(4));
}

/// Fraction of the image's pixels that are not white.
fn ink(img: &CGImage) -> f64 {
    let rep = objc2_app_kit::NSBitmapImageRep::initWithCGImage(objc2_app_kit::NSBitmapImageRep::alloc(), img);
    let (w, h) = (CGImage::width(Some(img)), CGImage::height(Some(img)));
    let mut inked = 0usize;
    let step = 4;
    let mut total = 0usize;
    for y in (0..h).step_by(step) {
        for x in (0..w).step_by(step) {
            total += 1;
            if let Some(c) = rep.colorAtX_y(x as isize, y as isize)
                && (c.redComponent() < 0.95 || c.greenComponent() < 0.95 || c.blueComponent() < 0.95)
            {
                inked += 1;
            }
        }
    }
    inked as f64 / total.max(1) as f64
}

fn pane_first_page(mtm: MainThreadMarker) {
    for (name, ratio) in [("sample.docx", 841.9 / 595.3), ("sample.pptx", 540.0 / 960.0)] {
        let img = render_first_page(&data(name), 600.0, &live()).unwrap();
        let (w, h) = (CGImage::width(Some(&img)) as f64, CGImage::height(Some(&img)) as f64);
        assert_eq!(w, 600.0);
        assert!((h / w - ratio).abs() < 0.01, "{name}: {w} × {h}");
        assert!(ink(&img) > 0.01, "{name}: page 1 has content");
        // Through the registry: the Office renderer draws it itself (no Quick Look).
        let req = Request { path: data(name), kind: Kind::Office, purpose: Purpose::Pane, size: (300.0, 400.0), dark: false };
        let p = prepare_guarded(pick(&req.kind, req.purpose), &req, &live()).unwrap();
        assert_eq!(p.renderer(), None, "{name}");
        let v = p.into_view(mtm);
        assert!(find::<NSImageView>(&v).is_some_and(|iv| iv.image().is_some()));
    }
}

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

fn spin(ms: u64) {
    let until = NSDate::dateWithTimeIntervalSinceNow(ms as f64 / 1000.0);
    NSRunLoop::currentRunLoop().runUntilDate(&until);
}

fn viewer_pages_tab(mtm: MainThreadMarker) {
    let (_, total) = render_pdf(&data("sample.docx"), &live()).unwrap();
    for (name, pages) in [("sample.docx", total), ("sample.pptx", 5)] {
        let req = Request { path: data(name), kind: Kind::Office, purpose: Purpose::Viewer, size: (900.0, 700.0), dark: false };
        let p = prepare_guarded(pick(&req.kind, req.purpose), &req, &live()).unwrap();
        let v = p.into_view(mtm);
        let seg = find::<NSSegmentedControl>(&v).unwrap();
        assert_eq!(seg.selectedSegment(), 0);
        assert_eq!(seg.labelForSegment(0).unwrap().to_string(), "Pages");
        assert_eq!(seg.labelForSegment(1).unwrap().to_string(), "Reading");
        let pdf = find::<PDFView>(&v).expect("the Pages tab is a PDF view");
        // SAFETY: PDFKit getters on the main thread.
        let count = || unsafe { pdf.document().map(|d| d.pageCount()).unwrap_or(0) };
        assert!(count() >= 1);
        assert!(unsafe { pdf.autoScales() });
        let t = Instant::now();
        while count() < pages && t.elapsed().as_secs() < 10 {
            spin(50);
        }
        assert_eq!(count(), pages, "{name}: the remaining pages arrive");
    }
}

fn discarded_viewer_jobs_free_their_chunks(mtm: MainThreadMarker) {
    // The job finishes (chunks and Done reach the main thread) before the view exists, and the
    // view is never built (the file is no longer current): its chunks must not stay queued.
    let req = Request { path: data("sample.docx"), kind: Kind::Office, purpose: Purpose::Viewer, size: (900.0, 700.0), dark: false };
    let p = prepare_guarded(pick(&req.kind, req.purpose), &req, &live()).unwrap();
    let t = Instant::now();
    while preview_ui::pages::pending_jobs() == 0 && t.elapsed().as_secs() < 5 {
        spin(20);
    }
    assert_eq!(preview_ui::pages::pending_jobs(), 1, "the chunks wait for a view");
    drop(p);
    spin(100);
    assert_eq!(preview_ui::pages::pending_jobs(), 0, "dropped with the result");
    // Built and then closed: nothing left either.
    let p = prepare_guarded(pick(&req.kind, req.purpose), &req, &live()).unwrap();
    let v = p.into_view(mtm);
    spin(300);
    drop(v);
    spin(100);
    assert_eq!(preview_ui::pages::pending_jobs(), 0);
}

fn hostile_image_is_skipped(_mtm: MainThreadMarker) {
    // A PNG header claiming 100,000 × 100,000 pixels in an otherwise normal document.
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("big.docx");
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    png.extend_from_slice(&100_000u32.to_be_bytes());
    png.extend_from_slice(&100_000u32.to_be_bytes());
    png.extend_from_slice(&[8, 2, 0, 0, 0, 0, 0, 0, 0]);
    let w = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main""#;
    let doc = format!(r#"<w:document {w}><w:body><w:p><w:r><w:t>Before</w:t></w:r><w:r><w:drawing><wp:inline><wp:extent cx="99999999999" cy="99999999999"/><a:blip r:embed="i"/></wp:inline></w:drawing></w:r><w:r><w:t>After</w:t></w:r></w:p></w:body></w:document>"#);
    let rels = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="i" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/a.png"/></Relationships>"#;
    let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let o = zip::write::SimpleFileOptions::default();
    for (n, b) in [("word/document.xml", doc.as_bytes()), ("word/_rels/document.xml.rels", rels.as_bytes()), ("word/media/a.png", &png[..])] {
        z.start_file(n, o).unwrap();
        z.write_all(b).unwrap();
    }
    std::fs::write(&p, z.finish().unwrap().into_inner()).unwrap();
    let t = Instant::now();
    let (bytes, n) = render_pdf(&p, &live()).unwrap();
    assert!(t.elapsed().as_secs() < 5);
    assert_eq!(n, 1);
    let text = norm(&Pdf::new(&bytes).text(0));
    assert!(text.contains("Before") && text.contains("After"), "{text}");
}

fn cancelled_stops(_mtm: MainThreadMarker) {
    let c = live();
    c.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(matches!(render_pdf(&data("sample.docx"), &c), Err(preview::Error::Cancelled)));
}

fn bench(_mtm: MainThreadMarker) {
    let Some(dir) = std::env::var_os("FERRITE_PAGES_BENCH") else { return };
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).collect();
    files.sort();
    for f in files {
        if preview_ui::pages::format_of(&f).is_none() {
            continue;
        }
        for round in ["cold", "warm"] {
            let t = Instant::now();
            let _ = render_first_page(&f, 600.0, &live());
            let pane = t.elapsed().as_secs_f64() * 1000.0;
            let t = Instant::now();
            let (_, n) = render_pdf(&f, &live()).unwrap();
            let all = t.elapsed().as_secs_f64() * 1000.0;
            println!(
                "bench {} ({round}): pane page 1 {pane:.1} ms; all {n} pages {all:.1} ms",
                f.file_name().unwrap().to_string_lossy()
            );
        }
        // FERRITE_PAGES_DUMP=<dir>: each page as a one-page PDF, to look at.
        if let Some(out) = std::env::var_os("FERRITE_PAGES_DUMP") {
            let (bytes, n) = render_pdf(&f, &live()).unwrap();
            let pdf = Pdf::new(&bytes);
            let stem = f.file_stem().unwrap().to_string_lossy().to_string();
            for i in 0..n.min(6) {
                // SAFETY: PDFKit getters.
                let d = unsafe { pdf.0.pageAtIndex(i).and_then(|p| p.dataRepresentation()) }.unwrap();
                std::fs::write(Path::new(&out).join(format!("{stem}-p{}.pdf", i + 1)), d.to_vec()).unwrap();
            }
        }
    }
}

fn footprint_mb() -> f64 {
    // SAFETY: proc_pid_rusage fills a rusage_info_v2 for RUSAGE_INFO_V2.
    unsafe {
        let mut info: libc::rusage_info_v2 = std::mem::zeroed();
        let r = libc::proc_pid_rusage(
            libc::getpid(),
            libc::RUSAGE_INFO_V2,
            (&mut info as *mut libc::rusage_info_v2).cast(),
        );
        if r == 0 { info.ri_phys_footprint as f64 / (1024.0 * 1024.0) } else { -1.0 }
    }
}

/// `FERRITE_PAGES_MEM=1`: footprint before and after repeated pane renders (caches settle after
/// the first; a leak keeps growing).
fn memory(_mtm: MainThreadMarker) {
    if std::env::var_os("FERRITE_PAGES_MEM").is_none() {
        return;
    }
    let start = footprint_mb();
    for round in 1..=20 {
        for name in ["sample.docx", "sample.pptx"] {
            objc2::rc::autoreleasepool(|_| drop(render_first_page(&data(name), 600.0, &live()).unwrap()));
        }
        if [1, 2, 5, 10, 20].contains(&round) {
            println!("memory after {round} rounds: {:.1} MB (start {start:.1})", footprint_mb());
        }
    }
    for round in 1..=5 {
        for name in ["sample.docx", "sample.pptx"] {
            objc2::rc::autoreleasepool(|_| drop(render_pdf(&data(name), &live()).unwrap()));
        }
        println!("memory after {round} full renders: {:.1} MB", footprint_mb());
    }
}

fn main() {
    let mtm = MainThreadMarker::new().expect("harness = false: main runs on the main thread");
    NSApplication::sharedApplication(mtm).setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    type Check = fn(MainThreadMarker);
    let tests: &[(&str, Check)] = &[
        ("docx_pages", docx_pages),
        ("pptx_slides", pptx_slides),
        ("pane_first_page", pane_first_page),
        ("viewer_pages_tab", viewer_pages_tab),
        ("discarded_viewer_jobs_free_their_chunks", discarded_viewer_jobs_free_their_chunks),
        ("hostile_image_is_skipped", hostile_image_is_skipped),
        ("cancelled_stops", cancelled_stops),
        ("bench", bench),
        ("memory", memory),
    ];
    let filters: Vec<String> = std::env::args().skip(1).filter(|a| !a.starts_with('-')).collect();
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
    println!("\ntest result: {}. {} passed; {} failed", if failed.is_empty() { "ok" } else { "FAILED" }, ran - failed.len(), failed.len());
    if !failed.is_empty() {
        std::process::exit(1);
    }
}
