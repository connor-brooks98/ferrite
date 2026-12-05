//! Text, code, JSON and Markdown renderers. Like `tests/apple.rs`, this target has
//! `harness = false`: `main` creates an NSApplication that can never activate (Prohibited policy),
//! never orders a window front, and runs each check on the main thread.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSAttachmentAttributeName, NSColor, NSColorSpace,
    NSFont, NSFontAttributeName, NSFontDescriptorSymbolicTraits, NSForegroundColorAttributeName,
    NSLinkAttributeName, NSParagraphStyle, NSParagraphStyleAttributeName, NSScrollView,
    NSTextTableBlock, NSTextView, NSView,
};
use objc2_core_foundation::{CFString, CFURL, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapContextCreateImage, CGColorSpace, CGContext, CGImageAlphaInfo,
};
use objc2_foundation::{MainThreadMarker, NSAttributedString, NSAttributedStringKey};
use objc2_image_io::CGImageDestination;
use preview::text::{Theme, highlight};
use preview::{Cancel, Kind};
use preview_ui::textview::{attributed_code, attributed_markdown};
use preview_ui::{Facts, Prepared, Purpose, Request, pick, prepare_guarded};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

fn live() -> Cancel {
    Arc::new(AtomicBool::new(false))
}

fn request(path: &Path, kind: Kind, purpose: Purpose) -> Request {
    Request {
        path: path.to_path_buf(),
        kind,
        purpose,
        size: (600.0, 400.0),
        dark: false,
    }
}

fn prepare(req: &Request) -> Box<dyn Prepared> {
    match prepare_guarded(pick(&req.kind, req.purpose), req, &live()) {
        Ok(p) => p,
        Err(e) => panic!("prepare failed for {}: {e:?}", req.path.display()),
    }
}

fn fact<'a>(facts: &'a Facts, label: &str) -> Option<&'a str> {
    facts
        .0
        .iter()
        .find(|(l, _)| l == label)
        .map(|(_, v)| v.as_str())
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

struct Dir(tempfile::TempDir);
impl Dir {
    fn new() -> Self {
        Dir(tempfile::tempdir().unwrap())
    }
    fn file(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }
    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let p = self.file(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }
}

fn md(text: &str, base: &Path, mtm: MainThreadMarker) -> Retained<NSAttributedString> {
    attributed_markdown(&preview::markdown::markdown(text, base), false, mtm)
}

/// UTF-16 index of the first occurrence of `needle` in `s`.
fn index_of(s: &NSAttributedString, needle: &str) -> usize {
    let full = s.string().to_string();
    let byte = full
        .find(needle)
        .unwrap_or_else(|| panic!("{needle:?} not in {full:?}"));
    full[..byte].encode_utf16().count()
}

fn attr(
    s: &NSAttributedString,
    key: &NSAttributedStringKey,
    at: usize,
) -> Option<Retained<AnyObject>> {
    // SAFETY: index within bounds (callers use indices of existing text); null range pointer.
    unsafe { s.attribute_atIndex_effectiveRange(key, at, std::ptr::null_mut()) }
}

fn font_at(s: &NSAttributedString, at: usize) -> Retained<NSFont> {
    // SAFETY: reading an AppKit key constant.
    let key = unsafe { NSFontAttributeName };
    attr(s, key, at)
        .expect("font attribute")
        .downcast::<NSFont>()
        .expect("NSFont")
}

/// sRGB components and alpha of the foreground colour at `at`.
fn rgb_at(s: &NSAttributedString, at: usize) -> Option<(f64, f64, f64, f64)> {
    // SAFETY: reading an AppKit key constant.
    let key = unsafe { NSForegroundColorAttributeName };
    let c = attr(s, key, at)?.downcast::<NSColor>().ok()?;
    let c = c.colorUsingColorSpace(&NSColorSpace::sRGBColorSpace())?;
    Some((
        c.redComponent(),
        c.greenComponent(),
        c.blueComponent(),
        c.alphaComponent(),
    ))
}

fn text_view(v: &Retained<NSView>) -> Retained<NSTextView> {
    find::<NSTextView>(v).expect("text view")
}

fn write_png(path: &Path, w: usize, h: usize) {
    let cs = CGColorSpace::new_device_rgb().unwrap();
    // SAFETY: null data lets CoreGraphics allocate; 8-bit RGBA premultiplied is a supported format.
    let ctx = unsafe {
        CGBitmapContextCreate(
            std::ptr::null_mut(),
            w,
            h,
            8,
            0,
            Some(&cs),
            CGImageAlphaInfo::PremultipliedLast.0,
        )
    }
    .unwrap();
    CGContext::set_rgb_fill_color(Some(&ctx), 0.2, 0.5, 0.8, 1.0);
    CGContext::fill_rect(
        Some(&ctx),
        CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w as f64, h as f64)),
    );
    let img = CGBitmapContextCreateImage(Some(&ctx)).unwrap();
    let url = CFURL::from_file_path(path).unwrap();
    // SAFETY: valid URL, UTI and count.
    unsafe {
        let dest =
            CGImageDestination::with_url(&url, &CFString::from_str("public.png"), 1, None).unwrap();
        dest.add_image(&img, None);
        assert!(dest.finalize());
    }
}

// ---- brief tests ----

fn markdown_heading_is_bold_large(mtm: MainThreadMarker) {
    let d = Dir::new();
    let s = md("# T", d.0.path(), mtm);
    let f = font_at(&s, 0);
    assert!(f.pointSize() >= 20.0, "size {}", f.pointSize());
    assert!(
        f.fontDescriptor()
            .symbolicTraits()
            .contains(NSFontDescriptorSymbolicTraits::TraitBold)
    );
}

fn markdown_link_attribute(mtm: MainThreadMarker) {
    let d = Dir::new();
    let s = md("[t](https://e.com)", d.0.path(), mtm);
    // SAFETY: reading an AppKit key constant.
    let key = unsafe { NSLinkAttributeName };
    let link = attr(&s, key, index_of(&s, "t")).expect("link attribute");
    let url = link.downcast::<objc2_foundation::NSURL>().expect("NSURL");
    assert_eq!(url.absoluteString().unwrap().to_string(), "https://e.com");
}

/// Only http, https and mailto targets are clickable; anything else (file:, smb:, custom
/// schemes, relative paths) is plain text, in links and linked images alike.
fn markdown_only_web_and_mail_links_are_clickable(mtm: MainThreadMarker) {
    let d = Dir::new();
    let src = "[a](HTTP://e.com) [b](mailto:x@e.com) [c](file:///Applications/Calculator.app) \
[d](smb://host/share) [e](x-man-page://ls) [f](run.command) [![g](nope.png)](file:///tmp/x)";
    let s = md(src, d.0.path(), mtm);
    // SAFETY: reading an AppKit key constant.
    let key = unsafe { NSLinkAttributeName };
    assert!(attr(&s, key, index_of(&s, "a")).is_some(), "http link");
    assert!(attr(&s, key, index_of(&s, "b")).is_some(), "mailto link");
    let plain = rgb_at(&s, index_of(&s, "c"));
    for t in ["c", "d", "e", "f", "g"] {
        let at = index_of(&s, t);
        assert!(attr(&s, key, at).is_none(), "{t} must not be clickable");
        assert_eq!(rgb_at(&s, at).is_some(), plain.is_some(), "{t}");
    }
    assert_ne!(rgb_at(&s, index_of(&s, "a")), rgb_at(&s, index_of(&s, "c")));
}

fn markdown_table_uses_text_table(mtm: MainThreadMarker) {
    let d = Dir::new();
    let s = md("| a | b |\n|---|--:|\n| 1 | 2 |\n", d.0.path(), mtm);
    // SAFETY: reading an AppKit key constant.
    let key = unsafe { NSParagraphStyleAttributeName };
    let style = attr(&s, key, index_of(&s, "2"))
        .expect("paragraph style")
        .downcast::<NSParagraphStyle>()
        .expect("NSParagraphStyle");
    let blocks = style.textBlocks();
    assert!(blocks.count() > 0, "no text blocks");
    let cell = blocks
        .lastObject()
        .unwrap()
        .downcast::<NSTextTableBlock>()
        .expect("table cell block");
    assert_eq!((cell.startingRow(), cell.startingColumn()), (1, 1));
    assert_eq!(cell.table().numberOfColumns(), 2);
    assert_eq!(
        style.alignment(),
        objc2_app_kit::NSTextAlignment::Right,
        "column alignment"
    );
    // The header row is bold.
    assert!(
        font_at(&s, index_of(&s, "a"))
            .fontDescriptor()
            .symbolicTraits()
            .contains(NSFontDescriptorSymbolicTraits::TraitBold)
    );
}

fn code_spans_colored(mtm: MainThreadMarker) {
    let text = "fn main(){}";
    let spans = highlight(text, "rs", Theme::Light, usize::MAX, &live());
    let s = attributed_code(text, &spans, mtm);
    assert_eq!(s.string().to_string(), text);
    assert_ne!(rgb_at(&s, 0), rgb_at(&s, 3), "fn vs main");
    let f = font_at(&s, 0);
    assert_eq!(f.pointSize(), 12.0);
    assert!(f.isFixedPitch());
}

/// The attributed string owns its characters: overwriting and freeing the Rust text it was
/// built from (without a copy) leaves it intact.
fn code_string_owns_its_text(mtm: MainThreadMarker) {
    let mut text = String::from("fn main() { let ünïcode = 1; }\n").repeat(1000);
    let want = text.clone();
    let spans = highlight(&text, "rs", Theme::Light, usize::MAX, &live());
    let s = attributed_code(&text, &spans, mtm);
    // SAFETY: overwriting with ASCII keeps the String valid UTF-8.
    unsafe { text.as_bytes_mut().fill(b'x') };
    drop(text);
    assert_eq!(s.string().to_string(), want);
}

fn latin1_detected_by_nsstring(mtm: MainThreadMarker) {
    let d = Dir::new();
    let p = d.write("cafe.txt", b"caf\xE9");
    let prepared = prepare(&request(&p, Kind::Text, Purpose::Pane));
    let facts = prepared.facts();
    let enc = fact(&facts, "Encoding").expect("encoding fact");
    assert!(enc.contains("Latin") || enc.contains("Windows"), "{enc}");
    let v = prepared.into_view(mtm);
    assert_eq!(text_view(&v).string().to_string(), "café");
}

/// Spec §6.4 (controller ruling D): Shift-JIS is found by the NSString fallback.
fn shift_jis_detected_by_nsstring(mtm: MainThreadMarker) {
    let d = Dir::new();
    let p = d.write("nihon.txt", &[0x93, 0xFA, 0x96, 0x7B]);
    let prepared = prepare(&request(&p, Kind::Text, Purpose::Pane));
    let facts = prepared.facts();
    let enc = fact(&facts, "Encoding").expect("encoding fact");
    assert!(enc.contains("Japanese") || enc.contains("Shift"), "{enc}");
    let v = prepared.into_view(mtm);
    assert_eq!(text_view(&v).string().to_string(), "日本");
}

// ---- further coverage ----

fn utf8_text_view_is_read_only(mtm: MainThreadMarker) {
    let d = Dir::new();
    let p = d.write("a.txt", "one\ntwo\nthree\n".as_bytes());
    let prepared = prepare(&request(&p, Kind::Text, Purpose::Pane));
    let facts = prepared.facts();
    assert_eq!(fact(&facts, "Encoding"), Some("UTF-8"));
    assert_eq!(fact(&facts, "Lines"), Some("3"));
    let v = prepared.into_view(mtm);
    assert!(find::<NSScrollView>(&v).is_some());
    let tv = text_view(&v);
    assert!(!tv.isEditable());
    assert!(tv.isSelectable());
    assert_eq!(tv.string().to_string(), "one\ntwo\nthree\n");
}

fn json_is_pretty_printed_and_colored(mtm: MainThreadMarker) {
    let d = Dir::new();
    let p = d.write("a.json", br#"{"key":[1,true]}"#);
    let prepared = prepare(&request(&p, Kind::Json, Purpose::Pane));
    let v = prepared.into_view(mtm);
    let tv = text_view(&v);
    let s = tv.string().to_string();
    assert!(s.contains("\n  \"key\": [\n    1,"), "{s}");
    // SAFETY: plain getter.
    let storage = unsafe { tv.textStorage() }.expect("storage");
    let key_at = index_of(&storage, "\"key\"");
    let num_at = index_of(&storage, "1");
    assert_ne!(rgb_at(&storage, key_at), rgb_at(&storage, num_at));
}

fn invalid_json_shown_as_is(mtm: MainThreadMarker) {
    let d = Dir::new();
    let p = d.write("bad.json", b"{not json");
    let prepared = prepare(&request(&p, Kind::Json, Purpose::Pane));
    let v = prepared.into_view(mtm);
    assert_eq!(text_view(&v).string().to_string(), "{not json");
}

fn viewer_code_has_ruler_and_find_bar(mtm: MainThreadMarker) {
    let d = Dir::new();
    let p = d.write("main.rs", b"fn main() {\n    println!(\"hi\");\n}\n");
    let prepared = prepare(&request(&p, Kind::Code("rs".into()), Purpose::Viewer));
    let v = prepared.into_view(mtm);
    let sv = find::<NSScrollView>(&v).expect("scroll view");
    assert!(sv.hasVerticalRuler() && sv.rulersVisible());
    let ruler = sv.verticalRulerView().expect("ruler");
    assert!(ruler.ruleThickness() > 0.0);
    let tv = text_view(&v);
    assert!(tv.usesFindBar());
    assert!(!tv.isEditable());
    // The text is written straight into the storage, in the code font, highlighted.
    // SAFETY: plain getter.
    let storage = unsafe { tv.textStorage() }.expect("storage");
    assert_eq!(storage.string().to_string(), "fn main() {\n    println!(\"hi\");\n}\n");
    assert!(font_at(&storage, 0).isFixedPitch());
    assert_ne!(rgb_at(&storage, 0), rgb_at(&storage, 3), "fn vs main");
    // The pane has no ruler.
    let pane = prepare(&request(&p, Kind::Code("rs".into()), Purpose::Pane)).into_view(mtm);
    let sv = find::<NSScrollView>(&pane).expect("scroll view");
    assert!(!sv.rulersVisible());
}

fn large_viewer_text_limits_highlighting(mtm: MainThreadMarker) {
    let d = Dir::new();
    let line = "let x = 42; // a comment that pads the line a bit more\n";
    let lines = 2 * 1024 * 1024 / line.len() + 1000;
    let p = d.write("big.rs", line.repeat(lines).as_bytes());
    let prepared = prepare(&request(&p, Kind::Code("rs".into()), Purpose::Viewer));
    let facts = prepared.facts();
    assert_eq!(
        fact(&facts, "Highlighting"),
        Some("First 20,000 lines"),
        "{facts:?}"
    );
    let v = prepared.into_view(mtm);
    let tv = text_view(&v);
    // SAFETY: plain getter.
    let storage = unsafe { tv.textStorage() }.expect("storage");
    let len = storage.length();
    let line_len = line.len();
    // Line 1 is highlighted ("let" keyword differs from "x"), the last line is not.
    assert_ne!(rgb_at(&storage, 0), rgb_at(&storage, 4));
    let last = len - line_len;
    assert_eq!(rgb_at(&storage, last), rgb_at(&storage, last + 4));
}

fn markdown_renderer_builds_view(mtm: MainThreadMarker) {
    let d = Dir::new();
    let p = d.write("r.md", b"# Title\n\nBody text.\n");
    let prepared = prepare(&request(&p, Kind::Markdown, Purpose::Pane));
    assert_eq!(prepared.renderer(), None);
    let v = prepared.into_view(mtm);
    let tv = text_view(&v);
    assert!(!tv.isEditable());
    let s = tv.string().to_string();
    assert!(s.contains("Title") && s.contains("Body text."), "{s}");
    assert!(!s.contains('#'), "{s}");
}

fn markdown_lists_tasks_quotes_footnotes(mtm: MainThreadMarker) {
    let d = Dir::new();
    let text = "- [x] done\n- [ ] todo\n\n1. one\n2. two\n\n- a\n  - nested\n\n> quoted\n\nSee[^n].\n\n[^n]: the note\n\nAfter.\n";
    let s = md(text, d.0.path(), mtm);
    let st = s.string().to_string();
    assert!(st.contains("☑\tdone") && st.contains("☐\ttodo"), "{st:?}");
    assert!(st.contains("1.\tone") && st.contains("2.\ttwo"), "{st:?}");
    assert!(st.contains("•\ta") && st.contains("◦\tnested"), "{st:?}");
    // Footnote definitions go to the end, after the body.
    assert!(
        st.find("the note").unwrap() > st.find("After.").unwrap(),
        "{st:?}"
    );
    // The quote is indented and secondary-coloured.
    // SAFETY: reading an AppKit key constant.
    let key = unsafe { NSParagraphStyleAttributeName };
    let style = attr(&s, key, index_of(&s, "quoted"))
        .unwrap()
        .downcast::<NSParagraphStyle>()
        .unwrap();
    assert!(style.headIndent() > 0.0);
    assert_ne!(
        rgb_at(&s, index_of(&s, "quoted")),
        rgb_at(&s, index_of(&s, "After."))
    );
}

fn markdown_inline_styles(mtm: MainThreadMarker) {
    let d = Dir::new();
    let s = md("**b** *i* ~~s~~ `c`", d.0.path(), mtm);
    let traits = |n: &str| {
        font_at(&s, index_of(&s, n))
            .fontDescriptor()
            .symbolicTraits()
    };
    assert!(traits("b").contains(NSFontDescriptorSymbolicTraits::TraitBold));
    assert!(traits("i").contains(NSFontDescriptorSymbolicTraits::TraitItalic));
    assert!(font_at(&s, index_of(&s, "c")).isFixedPitch());
    // SAFETY: reading an AppKit key constant.
    let key = unsafe { objc2_app_kit::NSStrikethroughStyleAttributeName };
    assert!(attr(&s, key, index_of(&s, "s")).is_some());
}

fn markdown_code_block_highlighted(mtm: MainThreadMarker) {
    let d = Dir::new();
    let s = md("```rust\nfn main(){}\n```\n", d.0.path(), mtm);
    let at = index_of(&s, "fn main");
    assert!(font_at(&s, at).isFixedPitch());
    assert_ne!(rgb_at(&s, at), rgb_at(&s, at + 3));
    // SAFETY: reading an AppKit key constant.
    let key = unsafe { NSParagraphStyleAttributeName };
    let style = attr(&s, key, at)
        .unwrap()
        .downcast::<NSParagraphStyle>()
        .unwrap();
    let block = style.textBlocks().firstObject().expect("code block");
    assert!(block.backgroundColor().is_some(), "code block background");
}

/// In the pane a cloud-only image is not decoded (that would download it): its alt text shows.
/// The viewer (an explicit open) decodes it. Marks the image with the background-test hook.
fn markdown_pane_skips_cloud_only_images(mtm: MainThreadMarker) {
    let d = Dir::new();
    let pic = d.file("pic.png");
    write_png(&pic, 40, 40);
    let p = d.write("n.md", b"![cloudpic](pic.png)\n");
    // SAFETY: this harness runs every check on the main thread, one at a time.
    unsafe {
        std::env::set_var("FERRITE_BACKGROUND", "1");
        std::env::set_var("FERRITE_TEST_DATALESS", &pic);
    }
    let shown = |purpose| {
        let v = prepare(&request(&p, Kind::Markdown, purpose)).into_view(mtm);
        text_view(&v).string().to_string()
    };
    let (pane, viewer) = (shown(Purpose::Pane), shown(Purpose::Viewer));
    // SAFETY: as above.
    unsafe {
        std::env::remove_var("FERRITE_TEST_DATALESS");
        std::env::remove_var("FERRITE_BACKGROUND");
    }
    assert!(pane.contains("cloudpic") && !pane.contains('\u{FFFC}'), "{pane:?}");
    assert!(viewer.contains('\u{FFFC}'), "{viewer:?}");
}

fn markdown_images(mtm: MainThreadMarker) {
    let d = Dir::new();
    write_png(&d.file("pic.png"), 2000, 100);
    let text = "![solo](pic.png)\n\n# Head ![inline](pic.png)\n\n![gone](missing.png) and ![remote](https://e.com/x.png)\n";
    let s = md(text, d.0.path(), mtm);
    let st = s.string().to_string();
    // SAFETY: reading an AppKit key constant.
    let key = unsafe { NSAttachmentAttributeName };
    let attachments: Vec<_> = st
        .encode_utf16()
        .enumerate()
        .filter(|(_, u)| *u == 0xFFFC)
        .filter_map(|(i, _)| attr(&s, key, i))
        .collect();
    assert_eq!(attachments.len(), 2, "{st:?}");
    for a in &attachments {
        let a = a
            .clone()
            .downcast::<objc2_app_kit::NSTextAttachment>()
            .unwrap();
        assert!(a.bounds().size.width <= 600.0, "{:?}", a.bounds());
        assert!(a.bounds().size.width > 0.0);
    }
    assert!(st.contains("gone") && st.contains("remote"), "{st:?}");
}

fn markdown_large_viewer_file_shown_as_source(mtm: MainThreadMarker) {
    let d = Dir::new();
    let text = "# Heading\n\nSome *text*.\n\n".repeat(4 * 1024 * 1024 / 24 + 10);
    let p = d.write("huge.md", text.as_bytes());
    let prepared = prepare(&request(&p, Kind::Markdown, Purpose::Viewer));
    assert!(fact(&prepared.facts(), "Shown as").is_some());
    let v = prepared.into_view(mtm);
    assert!(text_view(&v).string().to_string().starts_with("# Heading"));
}

/// Time `into_view` for `text` as Markdown; returns the view and milliseconds.
fn timed_markdown_view(
    d: &Dir,
    text: &str,
    purpose: Purpose,
    size: (f64, f64),
    mtm: MainThreadMarker,
) -> (Retained<NSView>, f64) {
    let p = d.write("long.md", text.as_bytes());
    let mut req = request(&p, Kind::Markdown, purpose);
    req.size = size;
    let prepared = prepare(&req);
    let t = std::time::Instant::now();
    let v = prepared.into_view(mtm);
    (v, t.elapsed().as_secs_f64() * 1000.0)
}

/// Regression (Task 10 review): a 251 KB Markdown file that is one 6,000-line Rust block, with
/// nothing after it (the reviewer's input). Highlighting runs off main, and the block is split
/// into chunks of `NSTextBlock`s so layout does not fix attributes across one huge block.
/// Release before the fixes: pane 524–708 ms, viewer 1.5–2.3 s; after: pane ~5–15 ms, viewer
/// ~90 ms. Debug builds get a looser limit.
fn markdown_long_code_block_into_view_is_fast(mtm: MainThreadMarker) {
    let d = Dir::new();
    let mut text = String::from("# Big code\n\n```rust\n");
    for _ in 0..6000 {
        text.push_str("let value = compute(&items, 1.5)?; // note\n");
    }
    text.push_str("```\n");
    let debug = cfg!(debug_assertions);

    let (v, ms) = timed_markdown_view(&d, &text, Purpose::Pane, (400.0, 600.0), mtm);
    println!("    markdown pane into_view: {ms:.1} ms");
    let limit = if debug { 400.0 } else { 100.0 };
    assert!(
        ms < limit,
        "pane into_view took {ms:.1} ms (limit {limit} ms)"
    );
    // SAFETY: plain getter.
    let storage = unsafe { text_view(&v).textStorage() }.expect("storage");
    let at = index_of(&storage, "let value");
    assert!(font_at(&storage, at).isFixedPitch());
    assert_ne!(
        rgb_at(&storage, at),
        rgb_at(&storage, at + 4),
        "highlighted"
    );
    // The pane shows the top 400 lines and summarises the rest.
    assert!(storage.string().to_string().contains("… 5,600 more lines"));

    let (v, ms) = timed_markdown_view(&d, &text, Purpose::Viewer, (900.0, 700.0), mtm);
    println!("    markdown viewer into_view: {ms:.1} ms");
    let limit = if debug { 1000.0 } else { 250.0 };
    assert!(
        ms < limit,
        "viewer into_view took {ms:.1} ms (limit {limit} ms)"
    );
    // SAFETY: plain getter.
    let storage = unsafe { text_view(&v).textStorage() }.expect("storage");
    let s = storage.string().to_string();
    assert_eq!(s.matches("let value").count(), 6000);
    // Highlighted to the end, across chunk boundaries.
    let last = s[..s.rfind("let value").unwrap()].encode_utf16().count();
    assert_ne!(rgb_at(&storage, last), rgb_at(&storage, last + 4));
}

/// The pane decodes local images only within its bitmap budget (12 MB); the rest show alt text.
fn markdown_pane_image_budget(mtm: MainThreadMarker) {
    let d = Dir::new();
    let mut text = String::new();
    for i in 0..4 {
        write_png(&d.file(&format!("big{i}.png")), 3000, 3000);
        text.push_str(&format!("![alt{i}](big{i}.png)\n\n"));
    }
    let p = d.write("imgs.md", text.as_bytes());
    // 600 pt pane: each image decodes to ~1136 px square, ~5.2 MB; two fit in 12 MB.
    let v = prepare(&request(&p, Kind::Markdown, Purpose::Pane)).into_view(mtm);
    // SAFETY: plain getter.
    let storage = unsafe { text_view(&v).textStorage() }.expect("storage");
    let st = storage.string().to_string();
    let attachments = st.encode_utf16().filter(|u| *u == 0xFFFC).count();
    assert_eq!(attachments, 2, "{st:?}");
    assert!(st.contains("alt2") && st.contains("alt3"), "{st:?}");
}

/// A Markdown file nested 200,000 levels deep is prepared on a 512 KB stack (a GCD worker's
/// size), dropped there, and turned into a view on the main thread, without overflowing.
fn markdown_deep_nesting_does_not_overflow(mtm: MainThreadMarker) {
    let d = Dir::new();
    let quotes = d.write("q.md", format!("{}deep", ">".repeat(200_000)).as_bytes());
    let lists = d.write("l.md", format!("{}x", "- ".repeat(100_000)).as_bytes());
    for p in [quotes, lists] {
        let req = request(&p, Kind::Markdown, Purpose::Pane);
        let small = |req: Request, keep: bool| {
            std::thread::Builder::new()
                .stack_size(512 << 10)
                .spawn(move || {
                    let prepared = prepare(&req);
                    if keep { Some(prepared) } else { None }
                })
                .unwrap()
                .join()
                .unwrap()
        };
        assert!(small(request(&p, Kind::Markdown, Purpose::Pane), false).is_none());
        let prepared = small(req, true).unwrap();
        let v = prepared.into_view(mtm);
        let s = text_view(&v).string().to_string();
        assert!(s.contains("deep") || s.contains('x'), "{}", s.len());
    }
}

fn main() {
    let mtm = MainThreadMarker::new().expect("harness = false: main runs on the main thread");
    // Never activates, never shows a Dock icon, never orders a window front.
    NSApplication::sharedApplication(mtm)
        .setActivationPolicy(NSApplicationActivationPolicy::Prohibited);

    type Check = fn(MainThreadMarker);
    let tests: &[(&str, Check)] = &[
        (
            "markdown_heading_is_bold_large",
            markdown_heading_is_bold_large,
        ),
        ("markdown_link_attribute", markdown_link_attribute),
        (
            "markdown_only_web_and_mail_links_are_clickable",
            markdown_only_web_and_mail_links_are_clickable,
        ),
        (
            "markdown_table_uses_text_table",
            markdown_table_uses_text_table,
        ),
        ("code_spans_colored", code_spans_colored),
        ("code_string_owns_its_text", code_string_owns_its_text),
        ("latin1_detected_by_nsstring", latin1_detected_by_nsstring),
        (
            "shift_jis_detected_by_nsstring",
            shift_jis_detected_by_nsstring,
        ),
        ("utf8_text_view_is_read_only", utf8_text_view_is_read_only),
        (
            "json_is_pretty_printed_and_colored",
            json_is_pretty_printed_and_colored,
        ),
        ("invalid_json_shown_as_is", invalid_json_shown_as_is),
        (
            "viewer_code_has_ruler_and_find_bar",
            viewer_code_has_ruler_and_find_bar,
        ),
        (
            "large_viewer_text_limits_highlighting",
            large_viewer_text_limits_highlighting,
        ),
        (
            "markdown_renderer_builds_view",
            markdown_renderer_builds_view,
        ),
        (
            "markdown_lists_tasks_quotes_footnotes",
            markdown_lists_tasks_quotes_footnotes,
        ),
        ("markdown_inline_styles", markdown_inline_styles),
        (
            "markdown_code_block_highlighted",
            markdown_code_block_highlighted,
        ),
        ("markdown_images", markdown_images),
        (
            "markdown_pane_skips_cloud_only_images",
            markdown_pane_skips_cloud_only_images,
        ),
        ("markdown_pane_image_budget", markdown_pane_image_budget),
        (
            "markdown_long_code_block_into_view_is_fast",
            markdown_long_code_block_into_view_is_fast,
        ),
        (
            "markdown_large_viewer_file_shown_as_source",
            markdown_large_viewer_file_shown_as_source,
        ),
        (
            "markdown_deep_nesting_does_not_overflow",
            markdown_deep_nesting_does_not_overflow,
        ),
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
