//! The preview pane: a third split item beside the content showing the selection's preview,
//! facts and actions. Also provides `PreviewArea`, the rendering surface the gallery reuses.
//!
//! Selection changes are debounced (80 ms) and every new selection cancels the previous render,
//! so only the last one is ever delivered. Disk reads (stat, the first 8 KiB for kind
//! detection, folder listings) happen off the main thread. Cloud-only files (`SF_DATALESS`) are
//! never read until "Download and Preview" is pressed.

use super::cell_render::{format_date, format_size, icon_for, kind_name};
use super::content::in_background;
use super::util::{display_name, file_url, ns};
use dispatch2::{DispatchQueue, DispatchTime, MainThreadBound};
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyClass, AnyObject, NSObject};
use objc2::{DefinedClass, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSButton, NSColor, NSFont, NSImage, NSImageScaling, NSImageView, NSLayoutConstraint,
    NSLayoutConstraintOrientation, NSLineBreakMode, NSStackView, NSTextAlignment, NSTextField,
    NSUserInterfaceLayoutOrientation, NSView, NSWorkspace,
};
use objc2_foundation::{MainThreadMarker, NSArray, NSObjectProtocol, NSRect};
use preview::{Cancel, Kind};
use preview_ui::{Facts, Purpose, Rendered, Request};
use std::cell::{Cell, RefCell};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Instant, SystemTime};

const DEBOUNCE_MS: u64 = 80;
/// `st_flags` bit for cloud-only files whose contents are not on this disk.
pub(super) const GONE: &str = "No longer available";
/// Width of the fact name column.
const KEY_WIDTH: f64 = 78.0;
const MARGIN: f64 = 12.0;

/// Low priority so long text shrinks (and truncates) instead of widening the pane.
const SHRINK: f32 = 250.0;

// ---------------------------------------------------------------------------------------------
// PreviewArea: the rendered view (or an icon / message) in a box.
// ---------------------------------------------------------------------------------------------

/// Hosts one rendered preview at a time. Starting a render cancels the previous one; the old
/// view is torn down (Quick Look views closed, players paused) when it is swapped out.
pub struct PreviewArea {
    host: Retained<NSView>,
    icon: Retained<NSImageView>,
    message: Retained<NSTextField>,
    content: RefCell<Option<Retained<NSView>>>,
    cancel: RefCell<Cancel>,
    generation: Cell<u64>,
    /// Gallery: when a renderer fails, show Quick Look's thumbnail instead of a message.
    ql_fallback: bool,
    /// Pane (the default) or the Ferrite Viewer's full-size rendering.
    purpose: Cell<Purpose>,
    /// Render at least this wide (points): the pane may still be opening when a render starts.
    min_width: Cell<f64>,
    // State for the window's status and the test driver.
    renderer: RefCell<String>,
    in_flight: Cell<bool>,
    started: Cell<u64>,
    delivered: RefCell<Vec<String>>,
    t0: Cell<Option<Instant>>,
    render_ms: Cell<f64>,
}

impl PreviewArea {
    pub fn new(mtm: MainThreadMarker, ql_fallback: bool) -> Rc<Self> {
        let host = NSView::new(mtm);
        let icon = NSImageView::new(mtm);
        icon.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        icon.setHidden(true);
        let message = label(mtm, "", NSLineBreakMode::ByTruncatingTail);
        message.setTextColor(Some(&NSColor::secondaryLabelColor()));
        message.setAlignment(NSTextAlignment::Center);
        message.setHidden(true);
        for v in [&*icon as &NSView, &message] {
            v.setTranslatesAutoresizingMaskIntoConstraints(false);
            host.addSubview(v);
        }
        NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&[
            icon.centerXAnchor()
                .constraintEqualToAnchor(&host.centerXAnchor()),
            icon.centerYAnchor()
                .constraintEqualToAnchor(&host.centerYAnchor()),
            icon.widthAnchor()
                .constraintLessThanOrEqualToConstant(128.0),
            icon.widthAnchor()
                .constraintLessThanOrEqualToAnchor(&host.widthAnchor()),
            icon.heightAnchor()
                .constraintEqualToAnchor(&icon.widthAnchor()),
            message
                .centerYAnchor()
                .constraintEqualToAnchor(&host.centerYAnchor()),
            message
                .leadingAnchor()
                .constraintEqualToAnchor(&host.leadingAnchor()),
            message
                .trailingAnchor()
                .constraintEqualToAnchor(&host.trailingAnchor()),
        ]));
        let w = icon.widthAnchor().constraintEqualToConstant(128.0);
        w.setPriority(SHRINK);
        w.setActive(true);
        Rc::new(PreviewArea {
            host,
            icon,
            message,
            content: RefCell::new(None),
            cancel: RefCell::new(Arc::new(AtomicBool::new(false))),
            generation: Cell::new(0),
            ql_fallback,
            purpose: Cell::new(Purpose::Pane),
            min_width: Cell::new(0.0),
            renderer: RefCell::new(String::new()),
            in_flight: Cell::new(false),
            started: Cell::new(0),
            delivered: RefCell::new(Vec::new()),
            t0: Cell::new(None),
            render_ms: Cell::new(-1.0),
        })
    }

    pub fn view(&self) -> Retained<NSView> {
        self.host.clone()
    }

    /// A surface for the Ferrite Viewer (full-size renderers, viewer limits).
    pub fn for_viewer(mtm: MainThreadMarker) -> Rc<Self> {
        let a = Self::new(mtm, false);
        a.purpose.set(Purpose::Viewer);
        a
    }

    /// Stop any render in progress (its result is never delivered).
    fn cancel_render(&self) {
        self.cancel.borrow().store(true, Ordering::Relaxed);
        self.generation.set(self.generation.get() + 1);
        self.in_flight.set(false);
    }

    /// Cancel any render and drop the shown preview, icon and message.
    pub fn clear(&self) {
        self.cancel_render();
        self.take_content();
        self.icon.setImage(None);
        self.icon.setHidden(true);
        self.message.setHidden(true);
        self.renderer.borrow_mut().clear();
    }

    fn take_content(&self) {
        if let Some(old) = self.content.borrow_mut().take() {
            teardown(&old, 0);
            old.removeFromSuperview();
        }
    }

    pub fn show_icon(&self, image: &NSImage) {
        self.clear();
        self.icon.setImage(Some(image));
        self.icon.setHidden(false);
    }

    pub fn show_message(&self, text: &str) {
        self.clear();
        self.message.setStringValue(&ns(text));
        self.message.setHidden(false);
    }

    /// Render `path` (detecting its kind off the main thread when `kind` is None). `done` gets
    /// the renderer's facts once the view is shown (None if it failed or was superseded).
    pub fn render(
        self: &Rc<Self>,
        path: PathBuf,
        kind: Option<Kind>,
        done: impl FnOnce(Option<Facts>) + 'static,
    ) {
        self.cancel_render();
        let cancel: Cancel = Arc::new(AtomicBool::new(false));
        *self.cancel.borrow_mut() = cancel.clone();
        let generation = self.generation.get();
        self.in_flight.set(true);
        self.t0.set(Some(Instant::now()));
        let me = Rc::downgrade(self);
        match kind {
            Some(k) => self.start(path, k, cancel, generation, Box::new(done)),
            None => in_background(
                {
                    let path = path.clone();
                    move || detect(&path)
                },
                move |k| {
                    let Some(me) = me.upgrade() else { return };
                    if me.generation.get() == generation {
                        me.start(path, k, cancel, generation, Box::new(done));
                    }
                },
            ),
        }
    }

    fn start(
        self: &Rc<Self>,
        path: PathBuf,
        kind: Kind,
        cancel: Cancel,
        generation: u64,
        done: Box<dyn FnOnce(Option<Facts>)>,
    ) {
        let mtm = MainThreadMarker::new().expect("main thread");
        let b = self.host.bounds().size;
        let size = if b.width >= 40.0 && b.height >= 40.0 {
            (b.width, b.height)
        } else {
            (260.0, 200.0)
        };
        let min_w = self.min_width.get();
        let size = if size.0 < min_w {
            (min_w, size.1.max(min_w * 0.75))
        } else {
            size
        };
        self.started.set(self.started.get() + 1);
        let req = Request {
            path: path.clone(),
            kind: kind.clone(),
            purpose: self.purpose.get(),
            size,
            dark: dark_mode(mtm),
        };
        let me = Rc::downgrade(self);
        preview_ui::render(req, cancel.clone(), mtm, move |r| {
            let Some(me) = me.upgrade() else { return };
            if me.generation.get() != generation {
                return;
            }
            match r {
                Rendered::View {
                    view,
                    facts,
                    renderer,
                } => {
                    me.install(view);
                    *me.renderer.borrow_mut() = renderer.to_string();
                    me.finished(&path);
                    done(Some(facts));
                }
                Rendered::Failed(_) if me.ql_fallback && kind != Kind::Binary => {
                    // Only Quick Look supports Binary: hand it the file.
                    me.start(path, Kind::Binary, cancel, generation, done);
                }
                Rendered::Failed(msg) => {
                    me.show_message(&msg);
                    me.finished(&path);
                    done(None);
                }
            }
        });
    }

    fn finished(&self, path: &Path) {
        self.in_flight.set(false);
        if let Some(t0) = self.t0.take() {
            self.render_ms.set(t0.elapsed().as_secs_f64() * 1000.0);
        }
        let mut d = self.delivered.borrow_mut();
        d.push(path.to_string_lossy().into_owned());
        if d.len() > 100 {
            d.remove(0);
        }
    }

    fn install(&self, view: Retained<NSView>) {
        self.take_content();
        self.icon.setHidden(true);
        self.message.setHidden(true);
        view.setTranslatesAutoresizingMaskIntoConstraints(true);
        view.setFrame(self.host.bounds());
        view.setAutoresizingMask(
            objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable
                | objc2_app_kit::NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        self.host.addSubview(&view);
        *self.content.borrow_mut() = Some(view);
    }

    pub fn renderer(&self) -> String {
        self.renderer.borrow().clone()
    }
    pub fn is_rendering(&self) -> bool {
        self.in_flight.get()
    }
    pub fn has_content(&self) -> bool {
        self.content.borrow().is_some()
    }
    /// Benchmarks: how long the last render took, start to view installed (ms; -1 before any).
    pub fn render_ms(&self) -> f64 {
        self.render_ms.get()
    }
    pub fn message(&self) -> Option<String> {
        (!self.message.isHidden()).then(|| self.message.stringValue().to_string())
    }
}

/// Close Quick Look views and pause players inside a view that is being swapped out.
fn teardown(v: &NSView, depth: usize) {
    if depth > 6 {
        return;
    }
    if let Some(ql) = v.downcast_ref::<objc2_quick_look_ui::QLPreviewView>() {
        // SAFETY: closing a preview view we own; it is not shown again.
        unsafe { ql.close() };
        return;
    }
    // Empty a text view's storage: AppKit's background layout can keep the storage of a large
    // file (48 MB for 50 MB of text) alive for tens of seconds after its window closed.
    if let Some(tv) = v.downcast_ref::<objc2_app_kit::NSTextView>()
        && !tv.isFieldEditor()
    {
        // SAFETY: plain getters and an edit of a storage we own, on the main thread.
        unsafe {
            if let Some(lm) = tv.layoutManager() {
                lm.setBackgroundLayoutEnabled(false);
            }
            if let Some(st) = tv.textStorage() {
                st.deleteCharactersInRange(objc2_foundation::NSRange::new(0, st.length()));
            }
        }
    }
    if let Some(cls) = AnyClass::get(c"AVPlayerView")
        && v.isKindOfClass(cls)
    {
        // SAFETY: AVPlayerView's `player` returns an AVPlayer (or nil); `pause` takes no args.
        unsafe {
            let player: *mut AnyObject = msg_send![v, player];
            if !player.is_null() {
                let _: () = msg_send![player, pause];
            }
        }
    }
    for sub in v.subviews().iter() {
        teardown(&sub, depth + 1);
    }
}

fn dark_mode(mtm: MainThreadMarker) -> bool {
    let app = objc2_app_kit::NSApplication::sharedApplication(mtm);
    app.effectiveAppearance().name().to_string().contains("Dark")
}

/// Paths whose first bytes `detect` read, recorded in background test runs only (the test
/// driver reports them to prove a cloud-only file was never read).
static READS: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

#[doc(hidden)]
pub(super) fn test_reads() -> Vec<String> {
    READS
        .lock()
        .map(|r| r.iter().map(|p| p.to_string_lossy().into_owned()).collect())
        .unwrap_or_default()
}

/// The first 8 KiB decide the kind (read off the main thread). Only a regular file (after
/// following symlinks) is opened: a FIFO or device would block, and those are `Binary`.
pub(super) fn detect(path: &Path) -> Kind {
    if !std::fs::metadata(path).is_ok_and(|m| m.is_file()) {
        return Kind::Binary;
    }
    if super::util::background_mode()
        && let Ok(mut r) = READS.lock()
    {
        r.push(path.to_path_buf());
    }
    let mut head = Vec::with_capacity(8192);
    if let Ok(f) = std::fs::File::open(path) {
        let _ = f.take(8192).read_to_end(&mut head);
    }
    preview::detect(path, &head)
}

/// Metadata of what `path` names: its target for a symlink (stat never downloads a cloud-only
/// file), the link itself when the target is missing.
pub(super) fn stat(path: &Path) -> std::io::Result<std::fs::Metadata> {
    std::fs::metadata(path).or_else(|_| std::fs::symlink_metadata(path))
}

/// Cloud-only: `SF_DATALESS` in the `st_flags` of `meta` (pass the target's metadata, from
/// `stat`). Background test runs can mark paths dataless with `FERRITE_TEST_DATALESS`.
pub(super) fn is_dataless(path: &Path, meta: &std::fs::Metadata) -> bool {
    preview::is_dataless(path, meta)
}

/// A single-line, truncating label that shrinks with the pane.
fn label(mtm: MainThreadMarker, text: &str, mode: NSLineBreakMode) -> Retained<NSTextField> {
    let l = NSTextField::labelWithString(&ns(text), mtm);
    l.setUsesSingleLineMode(true);
    l.setMaximumNumberOfLines(1);
    l.setLineBreakMode(mode);
    l.setTranslatesAutoresizingMaskIntoConstraints(false);
    l.setContentCompressionResistancePriority_forOrientation(
        SHRINK,
        NSLayoutConstraintOrientation::Horizontal,
    );
    l.setContentHuggingPriority_forOrientation(SHRINK, NSLayoutConstraintOrientation::Horizontal);
    l
}

fn button(mtm: MainThreadMarker, title: &str, target: &AnyObject, action: objc2::runtime::Sel) -> Retained<NSButton> {
    // SAFETY: target is the pane, which owns (and outlives) its buttons; the action exists.
    let b = unsafe { NSButton::buttonWithTitle_target_action(&ns(title), Some(target), Some(action), mtm) };
    b.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    b.setTranslatesAutoresizingMaskIntoConstraints(false);
    b.setContentCompressionResistancePriority_forOrientation(
        SHRINK,
        NSLayoutConstraintOrientation::Horizontal,
    );
    b.setHidden(true);
    b
}

// ---------------------------------------------------------------------------------------------
// PreviewPane
// ---------------------------------------------------------------------------------------------

/// What the background step found out about the selection.
enum Info {
    Gone,
    /// A regular file (or a symlink to one: `meta` is the target's, `link` says it's a link).
    File {
        meta: std::fs::Metadata,
        link: bool,
        dataless: bool,
        kind: Kind,
    },
    /// A FIFO, socket, device or broken symlink: never opened.
    Special {
        meta: std::fs::Metadata,
        link: bool,
    },
    /// Folders and packages: no read of their contents beyond the listing.
    Folder {
        meta: std::fs::Metadata,
        size: Option<u64>,
        items: Option<u64>,
        largest: Vec<(String, u64)>,
    },
    Many {
        count: usize,
        total: u64,
    },
}

/// One fact row: the row view, its name label and its value label.
type FactRow = (Retained<NSView>, Retained<NSTextField>, Retained<NSTextField>);

pub struct PaneIvars {
    root: Retained<NSView>,
    area: Rc<PreviewArea>,
    title: Retained<NSTextField>,
    facts: Retained<NSStackView>,
    /// Fact rows (row, name label, value label), reused from one selection to the next: on
    /// macOS 27 every text field added to a window leaves AppKit dependency records behind
    /// (its glass material context) that outlive the field, so building new rows for each
    /// preview grew the heap by a few KB per selection. Rows past `facts_used` are hidden.
    fact_rows: RefCell<Vec<FactRow>>,
    facts_used: Cell<usize>,
    view_btn: Retained<NSButton>,
    open_btn: Retained<NSButton>,
    download_btn: Retained<NSButton>,
    on_view: Box<dyn Fn(PathBuf)>,
    on_open_with: Box<dyn Fn(PathBuf)>,
    /// The selection shown (or about to be).
    shown: RefCell<Vec<PathBuf>>,
    /// Modified time of the single file shown, to notice it changing.
    stamp: Cell<Option<SystemTime>>,
    /// The single file shown is cloud-only and its kind (for "Download and Preview").
    pending_download: RefCell<Option<(PathBuf, Kind)>>,
    /// Bumped on every new selection; background work for older ones is dropped.
    generation: Arc<AtomicU64>,
    /// A selection is waiting for its debounce or background step.
    loading: Cell<bool>,
    t0: Cell<Option<Instant>>,
    total_ms: Cell<f64>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "FerritePreviewPane"]
    #[ivars = PaneIvars]
    pub struct PreviewPane;

    unsafe impl NSObjectProtocol for PreviewPane {}

    impl PreviewPane {
        #[unsafe(method(viewInViewer:))]
        fn view_in_viewer(&self, _s: Option<&AnyObject>) {
            if let Some(p) = self.single() {
                (self.ivars().on_view)(p);
            }
        }

        #[unsafe(method(openWithDefault:))]
        fn open_with_default(&self, _s: Option<&AnyObject>) {
            if let Some(p) = self.single() {
                (self.ivars().on_open_with)(p);
            }
        }

        #[unsafe(method(downloadAndPreview:))]
        fn download_and_preview(&self, _s: Option<&AnyObject>) {
            self.download();
        }
    }
);

impl PreviewPane {
    pub fn new(
        mtm: MainThreadMarker,
        on_view: Box<dyn Fn(PathBuf)>,
        on_open_with: Box<dyn Fn(PathBuf)>,
    ) -> Retained<Self> {
        let root = NSView::new(mtm);
        let area = PreviewArea::new(mtm, false);
        let title = label(mtm, "", NSLineBreakMode::ByTruncatingMiddle);
        title.setFont(Some(&NSFont::boldSystemFontOfSize(13.0)));
        let facts = NSStackView::new(mtm);
        facts.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
        facts.setAlignment(objc2_app_kit::NSLayoutAttribute::Leading);
        facts.setSpacing(4.0);
        facts.setTranslatesAutoresizingMaskIntoConstraints(false);
        // Buttons get their target once `self` exists.
        let placeholder = NSObject::new();
        let view_btn = button(mtm, "View in Ferrite Viewer", &placeholder, sel!(viewInViewer:));
        let open_btn = button(mtm, "Open", &placeholder, sel!(openWithDefault:));
        let download_btn = button(mtm, "Download and Preview", &placeholder, sel!(downloadAndPreview:));
        let this = Self::alloc(mtm).set_ivars(PaneIvars {
            root,
            area,
            title,
            facts,
            fact_rows: RefCell::new(Vec::new()),
            facts_used: Cell::new(0),
            view_btn,
            open_btn,
            download_btn,
            on_view,
            on_open_with,
            shown: RefCell::new(Vec::new()),
            stamp: Cell::new(None),
            pending_download: RefCell::new(None),
            generation: Arc::new(AtomicU64::new(0)),
            loading: Cell::new(false),
            t0: Cell::new(None),
            total_ms: Cell::new(-1.0),
        });
        // SAFETY: NSObject's init has this signature.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.layout();
        this
    }

    fn layout(&self) {
        let iv = self.ivars();
        for b in [&iv.view_btn, &iv.open_btn, &iv.download_btn] {
            // SAFETY: the pane owns its buttons, so it outlives them as their target.
            unsafe { b.setTarget(Some(self)) };
        }
        let root = &iv.root;
        let host = iv.area.view();
        host.setTranslatesAutoresizingMaskIntoConstraints(false);
        let views: [&NSView; 6] = [
            &host,
            &iv.title,
            &iv.facts,
            &iv.view_btn,
            &iv.open_btn,
            &iv.download_btn,
        ];
        for v in views {
            root.addSubview(v);
        }
        let top = root.safeAreaLayoutGuide().topAnchor();
        let lead = root.leadingAnchor();
        let trail = root.trailingAnchor();
        let mut c = vec![
            host.topAnchor().constraintEqualToAnchor_constant(&top, MARGIN),
            host.leadingAnchor()
                .constraintEqualToAnchor_constant(&lead, MARGIN),
            host.trailingAnchor()
                .constraintEqualToAnchor_constant(&trail, -MARGIN),
            host.heightAnchor()
                .constraintEqualToAnchor_multiplier(&host.widthAnchor(), 0.75),
            iv.title
                .topAnchor()
                .constraintEqualToAnchor_constant(&host.bottomAnchor(), 12.0),
            iv.title
                .leadingAnchor()
                .constraintEqualToAnchor_constant(&lead, MARGIN),
            iv.title
                .trailingAnchor()
                .constraintEqualToAnchor_constant(&trail, -MARGIN),
            iv.facts
                .topAnchor()
                .constraintEqualToAnchor_constant(&iv.title.bottomAnchor(), 8.0),
            iv.facts
                .leadingAnchor()
                .constraintEqualToAnchor_constant(&lead, MARGIN),
            iv.facts
                .trailingAnchor()
                .constraintEqualToAnchor_constant(&trail, -MARGIN),
        ];
        // Buttons stacked under the facts, left-aligned, never wider than the pane.
        let mut above = iv.facts.bottomAnchor();
        for b in [&iv.download_btn, &iv.view_btn, &iv.open_btn] {
            c.push(b.topAnchor().constraintEqualToAnchor_constant(&above, 8.0));
            c.push(b.leadingAnchor().constraintEqualToAnchor_constant(&lead, MARGIN - 6.0));
            c.push(
                b.trailingAnchor()
                    .constraintLessThanOrEqualToAnchor_constant(&trail, -(MARGIN - 6.0)),
            );
            above = b.bottomAnchor();
        }
        NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&c));
    }

    pub fn view(&self) -> Retained<NSView> {
        self.ivars().root.clone()
    }

    fn single(&self) -> Option<PathBuf> {
        match self.ivars().shown.borrow().as_slice() {
            [p] => Some(p.clone()),
            _ => None,
        }
    }

    /// Show `selection` after a short pause (cancelling whatever was being prepared). Showing
    /// the same selection again only checks that it still exists and hasn't changed.
    pub fn show(&self, selection: &[PathBuf]) {
        let iv = self.ivars();
        // The pane opens to the user's width; render for that even while it is still opening.
        iv.area
            .min_width
            .set((super::prefs::load_preview_width() - 2.0 * MARGIN).max(0.0));
        let same = *iv.shown.borrow() == selection;
        if same && !selection.is_empty() {
            if let [p] = selection {
                match stat(p) {
                    Err(_) => self.show_gone(),
                    Ok(m) if iv.stamp.get().is_some() && m.modified().ok() != iv.stamp.get() => {
                        self.schedule(selection.to_vec())
                    }
                    Ok(_) => {}
                }
            }
            return;
        }
        // The shown file vanished and took the selection with it: say so rather than go blank.
        // `show_gone` forgets the file, so this happens once; the next empty selection clears.
        if selection.is_empty()
            && let Some(p) = self.single()
            && stat(&p).is_err()
        {
            self.show_gone();
            return;
        }
        self.schedule(selection.to_vec());
    }

    /// The listing was refreshed (not a selection change): keep a "No longer available"
    /// message up while nothing is selected; otherwise behave like `show`.
    pub fn refresh(&self, selection: &[PathBuf]) {
        if selection.is_empty() && self.ivars().shown.borrow().is_empty() {
            return;
        }
        self.show(selection);
    }

    fn schedule(&self, selection: Vec<PathBuf>) {
        let iv = self.ivars();
        *iv.shown.borrow_mut() = selection;
        let generation = iv.generation.fetch_add(1, Ordering::Relaxed) + 1;
        iv.area.cancel_render();
        iv.loading.set(true);
        iv.t0.set(Some(Instant::now()));
        let mtm = self.mtm();
        let weak = MainThreadBound::new(Weak::from_retained(&self.retain()), mtm);
        let when = DispatchTime::NOW.time((DEBOUNCE_MS * 1_000_000) as i64);
        let _ = DispatchQueue::main().after(when, move || {
            let mtm = MainThreadMarker::new().expect("main");
            if let Some(me) = weak.into_inner(mtm).load()
                && me.ivars().generation.load(Ordering::Relaxed) == generation
            {
                me.load(generation);
            }
        });
    }

    /// Cancel everything and show nothing.
    pub fn clear(&self) {
        let iv = self.ivars();
        iv.generation.fetch_add(1, Ordering::Relaxed);
        iv.shown.borrow_mut().clear();
        iv.loading.set(false);
        iv.stamp.set(None);
        *iv.pending_download.borrow_mut() = None;
        iv.area.clear();
        self.set_header("", Vec::new());
        self.set_buttons(None, None, false);
    }

    /// Gather facts off the main thread, then fill in the pane.
    fn load(&self, generation: u64) {
        let sel = self.ivars().shown.borrow().clone();
        if sel.is_empty() {
            self.clear();
            return;
        }
        let gen_flag = self.ivars().generation.clone();
        let weak = Weak::from_retained(&self.retain());
        in_background(
            move || gather(&sel, &gen_flag, generation),
            move |info| {
                let Some(me) = weak.load() else { return };
                if me.ivars().generation.load(Ordering::Relaxed) != generation {
                    return;
                }
                if let Some(info) = info {
                    me.apply(info);
                }
            },
        );
    }

    fn apply(&self, info: Info) {
        let iv = self.ivars();
        *iv.pending_download.borrow_mut() = None;
        iv.stamp.set(None);
        match info {
            Info::Gone => self.show_gone(),
            Info::Many { count, total } => {
                // SAFETY: a standard named image.
                let img = NSImage::imageNamed(unsafe { objc2_app_kit::NSImageNameMultipleDocuments });
                match img {
                    Some(i) => iv.area.show_icon(&i),
                    None => iv.area.clear(),
                }
                self.set_header(
                    &format!("{count} items"),
                    vec![("Total size".into(), bytes(total))],
                );
                self.set_buttons(None, None, false);
                self.done_loading();
            }
            Info::Folder {
                meta,
                size,
                items,
                largest,
            } => {
                let path = self.single().unwrap_or_default();
                let e = entry_for(&path, &meta, false, false);
                iv.area.show_icon(&icon_for(&e, 128.0));
                let mut f = vec![
                    ("Kind".to_string(), kind_name(&e)),
                    ("Size".into(), size.map(bytes).unwrap_or_else(|| "--".into())),
                ];
                if let Some(n) = items {
                    f.push(("Items".into(), format!("{n}")));
                }
                f.push(("Modified".into(), format_date(e.modified)));
                for (i, (name, sz)) in largest.into_iter().enumerate() {
                    let key = if i == 0 { "Largest" } else { "" };
                    f.push((key.into(), format!("{name} — {}", bytes(sz))));
                }
                self.set_header(&display_name(&path), f);
                let package = NSWorkspace::sharedWorkspace().isFilePackageAtPath(&ns(&path.to_string_lossy()));
                self.set_buttons(None, package.then(|| path.clone()), false);
                self.done_loading();
            }
            Info::Special { meta, link } => {
                let path = self.single().unwrap_or_default();
                let e = entry_for(&path, &meta, false, link);
                self.set_header(
                    &display_name(&path),
                    vec![
                        ("Kind".to_string(), kind_name(&e)),
                        ("Modified".into(), format_date(e.modified)),
                    ],
                );
                iv.area.show_message("Can't preview this file");
                self.set_buttons(None, None, false);
                self.done_loading();
            }
            Info::File {
                meta,
                link,
                dataless,
                kind,
            } => {
                let path = self.single().unwrap_or_default();
                let e = entry_for(&path, &meta, dataless, link);
                iv.stamp.set(meta.modified().ok());
                let mut f = vec![
                    ("Kind".to_string(), kind_name(&e)),
                    ("Size".into(), format_size(&e)),
                    ("Modified".into(), format_date(e.modified)),
                ];
                if dataless {
                    f.push(("Status".into(), "Stored in iCloud".into()));
                }
                self.set_header(&display_name(&path), f);
                let viewer = preview::viewer_supports(&kind).then(|| path.clone());
                if dataless {
                    // Never read a cloud-only file on a click: icon and facts only.
                    iv.area.show_icon(&icon_for(&e, 128.0));
                    *iv.pending_download.borrow_mut() = Some((path.clone(), kind));
                    self.set_buttons(None, Some(path), true);
                    self.done_loading();
                } else {
                    self.set_buttons(viewer, Some(path.clone()), false);
                    self.render(path, kind);
                }
            }
        }
    }

    fn render(&self, path: PathBuf, kind: Kind) {
        let weak = Weak::from_retained(&self.retain());
        let generation = self.ivars().generation.load(Ordering::Relaxed);
        self.ivars().area.render(path, Some(kind), move |facts| {
            let Some(me) = weak.load() else { return };
            if me.ivars().generation.load(Ordering::Relaxed) != generation {
                return;
            }
            if let Some(Facts(f)) = facts {
                for (k, v) in f {
                    me.add_fact(&k, &v);
                }
            }
            me.done_loading();
        });
    }

    fn done_loading(&self) {
        let iv = self.ivars();
        iv.loading.set(false);
        if let Some(t0) = iv.t0.take() {
            iv.total_ms.set(t0.elapsed().as_secs_f64() * 1000.0);
        }
    }

    fn download(&self) {
        let Some((path, kind)) = self.ivars().pending_download.borrow_mut().take() else {
            return;
        };
        let viewer = preview::viewer_supports(&kind).then(|| path.clone());
        self.set_buttons(viewer, Some(path.clone()), false);
        self.ivars().loading.set(true);
        self.ivars().t0.set(Some(Instant::now()));
        self.render(path, kind);
    }

    fn show_gone(&self) {
        let iv = self.ivars();
        iv.generation.fetch_add(1, Ordering::Relaxed);
        iv.loading.set(false);
        iv.stamp.set(None);
        *iv.pending_download.borrow_mut() = None;
        iv.area.show_message(GONE);
        let name = self
            .single()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default();
        self.set_header(&name, Vec::new());
        self.set_buttons(None, None, false);
        // Forget it: deselecting or browsing elsewhere then clears the message.
        iv.shown.borrow_mut().clear();
    }

    fn set_header(&self, title: &str, facts: Vec<(String, String)>) {
        let iv = self.ivars();
        iv.title.setStringValue(&ns(title));
        for (row, _, _) in iv.fact_rows.borrow().iter() {
            row.setHidden(true);
        }
        iv.facts_used.set(0);
        for (k, v) in facts {
            self.add_fact(&k, &v);
        }
    }

    /// One "name  value" row; names/paths truncate in the middle, other values at the end.
    /// Reuses a hidden row when there is one.
    fn add_fact(&self, key: &str, value: &str) {
        let iv = self.ivars();
        let middle = matches!(key, "Largest" | "" | "Where" | "Path" | "Name");
        let mode = if middle {
            NSLineBreakMode::ByTruncatingMiddle
        } else {
            NSLineBreakMode::ByTruncatingTail
        };
        let n = iv.facts_used.get();
        if n == iv.fact_rows.borrow().len() {
            let row = self.new_fact_row();
            iv.fact_rows.borrow_mut().push(row);
        }
        let rows = iv.fact_rows.borrow();
        let (row, k, v) = &rows[n];
        k.setStringValue(&ns(key));
        v.setStringValue(&ns(value));
        v.setLineBreakMode(mode);
        row.setHidden(false);
        iv.facts_used.set(n + 1);
    }

    fn new_fact_row(&self) -> FactRow {
        let mtm = self.mtm();
        let iv = self.ivars();
        let row = NSView::new(mtm);
        row.setTranslatesAutoresizingMaskIntoConstraints(false);
        let k = label(mtm, "", NSLineBreakMode::ByTruncatingTail);
        k.setTextColor(Some(&NSColor::secondaryLabelColor()));
        k.setAlignment(NSTextAlignment::Right);
        k.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        let v = label(mtm, "", NSLineBreakMode::ByTruncatingTail);
        v.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        row.addSubview(&k);
        row.addSubview(&v);
        iv.facts.addArrangedSubview(&row);
        NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&[
            row.leadingAnchor()
                .constraintEqualToAnchor(&iv.facts.leadingAnchor()),
            row.trailingAnchor()
                .constraintEqualToAnchor(&iv.facts.trailingAnchor()),
            k.leadingAnchor().constraintEqualToAnchor(&row.leadingAnchor()),
            k.widthAnchor().constraintEqualToConstant(KEY_WIDTH),
            k.topAnchor().constraintEqualToAnchor(&row.topAnchor()),
            k.bottomAnchor().constraintEqualToAnchor(&row.bottomAnchor()),
            v.leadingAnchor()
                .constraintEqualToAnchor_constant(&k.trailingAnchor(), 8.0),
            v.trailingAnchor().constraintEqualToAnchor(&row.trailingAnchor()),
            v.firstBaselineAnchor()
                .constraintEqualToAnchor(&k.firstBaselineAnchor()),
        ]));
        (row, k, v)
    }

    /// `view`: show "View in Ferrite Viewer" for this file; `open`: "Open with ⟨default app⟩".
    fn set_buttons(&self, view: Option<PathBuf>, open: Option<PathBuf>, download: bool) {
        let iv = self.ivars();
        iv.view_btn.setHidden(view.is_none());
        iv.download_btn.setHidden(!download);
        match open {
            Some(p) => {
                let app = NSWorkspace::sharedWorkspace()
                    .URLForApplicationToOpenURL(&file_url(&p))
                    .and_then(|u| super::util::url_path(&u));
                let title = match app {
                    Some(a) => {
                        let name = display_name(&a);
                        format!("Open with {}", name.strip_suffix(".app").unwrap_or(&name))
                    }
                    None => "Open".into(),
                };
                iv.open_btn.setTitle(&ns(&title));
                iv.open_btn.setHidden(false);
            }
            None => iv.open_btn.setHidden(true),
        }
    }

    // ----- test driver -----

    /// Waiting for a debounce, the background step or a render.
    /// Current width of the pane in points (0 when collapsed).
    pub fn test_width(&self) -> f64 {
        self.ivars().root.frame().size.width
    }

    pub fn test_busy(&self) -> bool {
        self.ivars().loading.get() || self.ivars().area.is_rendering()
    }

    pub fn test_press(&self, which: &str) {
        let iv = self.ivars();
        let b = match which {
            "view" => &iv.view_btn,
            "download" => &iv.download_btn,
            _ => &iv.open_btn,
        };
        if !b.isHidden() {
            // SAFETY: a nil sender; the action is one of the pane's own methods.
            unsafe { b.performClick(None) };
        }
    }

    /// The pane as JSON fields (no braces): renderer, timings, facts, message, buttons, counters.
    /// Reading it takes the list of delivered renders.
    pub fn test_json(&self) -> String {
        let iv = self.ivars();
        let area = &iv.area;
        let facts: Vec<String> = iv
            .facts
            .arrangedSubviews()
            .iter()
            .filter(|row| !row.isHidden())
            .filter_map(|row| {
                let subs = row.subviews();
                let text = |i: usize| {
                    subs.objectAtIndex(i)
                        .downcast::<NSTextField>()
                        .map(|t| t.stringValue().to_string())
                        .unwrap_or_default()
                };
                (subs.count() == 2).then(|| format!("[{},{}]", json(&text(0)), json(&text(1))))
            })
            .collect();
        let buttons: Vec<String> = [&iv.download_btn, &iv.view_btn, &iv.open_btn]
            .iter()
            .filter(|b| !b.isHidden())
            .map(|b| json(&b.title().to_string()))
            .collect();
        let delivered: Vec<String> = std::mem::take(&mut *area.delivered.borrow_mut())
            .iter()
            .map(|p| json(p))
            .collect();
        let started = area.started.replace(0);
        format!(
            "\"renderer\":{},\"render_ms\":{:.1},\"total_ms\":{:.1},\"name\":{},\"facts\":[{}],\"message\":{},\"buttons\":[{}],\"delivered\":[{}],\"started\":{},\"has_content\":{},\"hidden\":{},\"reads\":[{}]",
            json(&area.renderer()),
            area.render_ms.get(),
            iv.total_ms.get(),
            json(&iv.title.stringValue().to_string()),
            facts.join(","),
            area.message().map(|m| json(&m)).unwrap_or_else(|| "null".into()),
            buttons.join(","),
            delivered.join(","),
            started,
            area.has_content(),
            hidden_in_window(&iv.root),
            test_reads().iter().map(|p| json(p)).collect::<Vec<_>>().join(","),
        )
    }

    /// Every visible label and button title in the pane: text, frame in pane coordinates,
    /// whether it lies inside the pane's bounds, is single-line, and truncates.
    pub fn test_layout_json(&self) -> String {
        let root = &self.ivars().root;
        root.layoutSubtreeIfNeeded();
        let bounds = root.bounds();
        let mut out = Vec::new();
        collect_labels(root, root, bounds, &mut out);
        format!(
            "\"pane\":[{:.1},{:.1},{:.1},{:.1}],\"labels\":[{}]",
            bounds.origin.x,
            bounds.origin.y,
            bounds.size.width,
            bounds.size.height,
            out.join(",")
        )
    }
}

fn hidden_in_window(v: &NSView) -> bool {
    v.isHiddenOrHasHiddenAncestor() || v.window().is_none() || v.frame().size.width < 1.0
}

fn collect_labels(root: &NSView, v: &NSView, bounds: NSRect, out: &mut Vec<String>) {
    for sub in v.subviews().iter() {
        if sub.isHidden() {
            continue;
        }
        let text = if let Some(t) = sub.downcast_ref::<NSTextField>() {
            Some((t.stringValue().to_string(), t.usesSingleLineMode() && t.maximumNumberOfLines() == 1, t.lineBreakMode()))
        } else {
            sub.downcast_ref::<NSButton>()
                .map(|b| (b.title().to_string(), b.usesSingleLineMode() || b.lineBreakMode() != NSLineBreakMode::ByWordWrapping, b.lineBreakMode()))
        };
        if let Some((text, single, mode)) = text {
            if text.is_empty() {
                continue;
            }
            let f = root.convertRect_fromView(sub.bounds(), Some(&sub));
            let inside = f.origin.x >= bounds.origin.x - 0.5
                && f.origin.y >= bounds.origin.y - 0.5
                && f.origin.x + f.size.width <= bounds.origin.x + bounds.size.width + 0.5
                && f.origin.y + f.size.height <= bounds.origin.y + bounds.size.height + 0.5;
            let truncates = matches!(
                mode,
                NSLineBreakMode::ByTruncatingHead
                    | NSLineBreakMode::ByTruncatingMiddle
                    | NSLineBreakMode::ByTruncatingTail
            );
            out.push(format!(
                "{{\"text\":{},\"frame\":[{:.1},{:.1},{:.1},{:.1}],\"inside\":{inside},\"single_line\":{single},\"truncates\":{truncates}}}",
                json(&text),
                f.origin.x,
                f.origin.y,
                f.size.width,
                f.size.height
            ));
            continue;
        }
        collect_labels(root, &sub, bounds, out);
    }
}

fn json(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn bytes(n: u64) -> String {
    objc2_foundation::NSByteCountFormatter::stringFromByteCount_countStyle(
        n as i64,
        objc2_foundation::NSByteCountFormatterCountStyle::File,
    )
    .to_string()
}

/// An `Entry` for the shared icon / kind / size / date helpers.
fn entry_for(path: &Path, meta: &std::fs::Metadata, dataless: bool, link: bool) -> fs_core::Entry {
    use std::os::unix::fs::MetadataExt;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut flags = fs_core::EntryFlags::empty();
    if meta.is_dir() {
        flags.insert(fs_core::EntryFlags::DIR);
        if NSWorkspace::sharedWorkspace().isFilePackageAtPath(&ns(&path.to_string_lossy())) {
            flags.insert(fs_core::EntryFlags::PACKAGE);
        }
    }
    if link || meta.file_type().is_symlink() {
        flags.insert(fs_core::EntryFlags::SYMLINK);
    }
    if dataless {
        flags.insert(fs_core::EntryFlags::DATALESS);
    }
    fs_core::Entry {
        path: path.to_path_buf(),
        kind: fs_core::kind_for(&name, flags),
        name,
        flags,
        size: if meta.is_dir() { 0 } else { meta.len() },
        alloc_size: meta.blocks() * 512,
        modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        created: meta.created().unwrap_or(SystemTime::UNIX_EPOCH),
        added: None,
        dev: meta.dev(),
        inode: meta.ino(),
    }
}

/// Background step for a selection. None when superseded by a newer selection.
fn gather(sel: &[PathBuf], gen_flag: &AtomicU64, generation: u64) -> Option<Info> {
    let stale = || gen_flag.load(Ordering::Relaxed) != generation;
    if sel.len() > 1 {
        let mut total = 0u64;
        for p in sel {
            if stale() {
                return None;
            }
            match stat(p) {
                Ok(m) if m.is_dir() => {
                    total += super::index_service::folder_size(p).map_or(0, |(l, _)| l)
                }
                Ok(m) => total += m.len(),
                Err(_) => {}
            }
        }
        return Some(Info::Many {
            count: sel.len(),
            total,
        });
    }
    let path = &sel[0];
    // Follow a symlink: a link to a folder is shown as that folder, and a link to a cloud-only
    // file is cloud-only.
    let Ok(meta) = stat(path) else {
        return Some(Info::Gone);
    };
    let link = std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
    if meta.is_dir() {
        // The index knows a linked folder by its target's path (as the link names it: no
        // canonicalising, which would turn /var into /private/var).
        let real = match std::fs::read_link(path) {
            Ok(t) if link && t.is_absolute() => t,
            Ok(t) if link => path.parent().map_or(t.clone(), |p| p.join(&t)),
            _ => path.clone(),
        };
        let path = &real;
        let size = super::index_service::folder_size(path).map(|(l, _)| l);
        let sizes = super::index_service::child_folder_sizes(path).unwrap_or_default();
        let mut children: Vec<(String, u64)> = Vec::new();
        let mut count = 0u64;
        if let Ok(rd) = std::fs::read_dir(path) {
            for e in rd.flatten() {
                if count.is_multiple_of(256) && stale() {
                    return None;
                }
                count += 1;
                let name = e.file_name().to_string_lossy().into_owned();
                let sz = match e.metadata() {
                    Ok(m) if m.is_dir() => sizes.get(&name).copied().unwrap_or(0),
                    Ok(m) => m.len(),
                    Err(_) => 0,
                };
                children.push((name, sz));
            }
        }
        children.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        children.truncate(3);
        children.retain(|c| c.1 > 0);
        // Items: the index's count (everything inside, as Get Info shows); before the folder is
        // indexed, the number of items directly inside.
        let items = super::index_service::item_count(path).or(Some(count));
        return Some(Info::Folder {
            meta,
            size,
            items,
            largest: children,
        });
    }
    if !meta.is_file() {
        return Some(Info::Special { meta, link });
    }
    let dataless = is_dataless(path, &meta);
    // A cloud-only file's name decides its kind: reading its first bytes would download it.
    let kind = if dataless {
        preview::detect(path, &[])
    } else {
        detect(path)
    };
    Some(Info::File {
        meta,
        link,
        dataless,
        kind,
    })
}
