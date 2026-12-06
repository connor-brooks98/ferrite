//! Ferrite Viewer: the Ferrite executable started by Ferrite as `Ferrite --viewer`.
//!
//! It reads `open` lines from stdin (see `viewer_link` for the protocol), shows one window per
//! file with the full-size renderers, and writes `reveal` / `closed` to stdout. It exits when
//! its last window closes or when its stdin closes (Ferrite quit or died), so all of its memory
//! goes back to the system.
//!
//! Background mode (`FERRITE_BACKGROUND=1`): Accessory policy (no Dock icon; Prohibited may not
//! create windows), windows are ordered behind others and nothing is activated.
//!
//! Test driver (`FERRITE_TEST_SCRIPT`, output appended to `FERRITE_TEST_OUT` with
//! `"process":"viewer"`): `viewerwait`, `viewerdump <label>`, `viewernext`, `viewerprev`,
//! `vieweropen <path>`, `viewerclose`, `viewerbutton reveal|openwith`, `mark <label>`,
//! `wait <ms>`, `quit`. Dumps carry `render_ms` and `loaded_epoch` (benchmarks).

use super::content::in_background;
use super::preview_pane::{GONE, PreviewArea};
use super::util::{background_mode, display_name, file_url, ns, url_path};
use super::viewer_link::{encode_reveal, parse_open};
use dispatch2::{DispatchQueue, DispatchTime};
use fs_core::{ListOptions, SortKey, finder_name_cmp, list_dir, sort_entries};
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, NSObject, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate, NSAutoresizingMaskOptions,
    NSBackingStoreType, NSButton, NSEventModifierFlags, NSImage, NSLayoutConstraintOrientation,
    NSLineBreakMode, NSMenu, NSMenuItem, NSPasteboard, NSPasteboardWriting, NSRunningApplication,
    NSScrollView, NSSearchField, NSSharingServicePickerDelegate, NSSharingServicePickerToolbarItem,
    NSSharingServicePickerToolbarItemDelegate, NSTextFinderAction, NSTextView, NSToolbar,
    NSToolbarDelegate, NSToolbarDisplayMode, NSToolbarFlexibleSpaceItemIdentifier, NSToolbarItem,
    NSView, NSWindow, NSWindowDelegate, NSWindowStyleMask, NSWorkspace,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSCopying, NSNotification, NSObjectProtocol, NSPoint, NSRect,
    NSSize, NSString, NSStringCompareOptions,
};
use objc2_pdf_kit::{PDFSelection, PDFView};
use preview_ui::Facts;
use std::cell::{Cell, OnceCell, RefCell};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;

const ZOOM_STEP: f64 = 1.25;
/// How often open files are checked for deletion or replacement.
const WATCH_MS: u64 = 1500;

const ZOOM_OUT: &str = "viewer.zoomOut";
const ZOOM_IN: &str = "viewer.zoomIn";
const ZOOM_ACTUAL: &str = "viewer.zoomActual";
const ZOOM_FIT: &str = "viewer.zoomToFit";
const FIND: &str = "viewer.find";
const COPY: &str = "viewer.copy";
const SHARE: &str = "viewer.share";
const OPEN_WITH: &str = "viewer.openWith";
const REVEAL: &str = "viewer.reveal";
/// Height of the PDF find bar above the document.
const FIND_BAR_H: f64 = 34.0;

thread_local! {
    /// Open viewer windows, oldest first.
    static WINDOWS: RefCell<Vec<Retained<ViewerWindow>>> = const { RefCell::new(Vec::new()) };
}

pub fn run() {
    let mtm = MainThreadMarker::new().expect("the viewer must start on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(if background_mode() {
        NSApplicationActivationPolicy::Accessory
    } else {
        NSApplicationActivationPolicy::Regular
    });
    app.setMainMenu(Some(&build_menu(mtm)));
    super::prefs::apply_appearance(mtm);
    let delegate = ViewerAppDelegate::new(mtm);
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    std::thread::Builder::new()
        .name("viewer-stdin".into())
        .spawn(read_stdin)
        .expect("start the viewer's input thread");
    watch_later();
    if background_mode() || std::env::var_os("FERRITE_TEST_SCRIPT").is_some() {
        super::util::hold_awake_for_tests();
    }
    driver::start_if_requested();
    app.run();
    drop(delegate);
}

static CLOSED_SENT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Tell Ferrite this viewer is going away on purpose (last window closed, or ⌘Q), once.
fn say_closed() {
    if !CLOSED_SENT.swap(true, std::sync::atomic::Ordering::Relaxed) {
        reply("closed\n");
    }
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "FerriteViewerAppDelegate"]
    pub struct ViewerAppDelegate;

    unsafe impl NSObjectProtocol for ViewerAppDelegate {}

    unsafe impl NSApplicationDelegate for ViewerAppDelegate {
        /// ⌘Q: a clean end, not a crash, as far as Ferrite is concerned.
        #[unsafe(method(applicationWillTerminate:))]
        fn will_terminate(&self, _n: &NSNotification) {
            say_closed();
        }
    }
);

impl ViewerAppDelegate {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        // SAFETY: NSObject's init on a freshly allocated object.
        unsafe { msg_send![Self::alloc(mtm), init] }
    }
}

fn read_stdin() {
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        // Ferrite's Settings changed Light / Dark / Automatic (already saved in defaults).
        if let Some(key) = line.strip_prefix("appearance ") {
            let which = crate::model::Appearance::from_key(key.trim());
            DispatchQueue::main().exec_async(move || {
                super::prefs::set_app_appearance(MainThreadMarker::new().expect("main thread"), which)
            });
            continue;
        }
        if let Some((path, sort, asc)) = parse_open(&line) {
            // In a pool of its own: opens from Ferrite reach the viewer without any event, and
            // main-queue blocks run outside AppKit's per-event autorelease pool.
            DispatchQueue::main()
                .exec_async(move || objc2::rc::autoreleasepool(|_| open(path, sort, asc)));
        }
    }
    // Ferrite quit or died: so does its viewer. Exit from this thread, not through the main
    // queue: a main thread stuck in a framework (a PDF, USDZ or Quick Look view loads there)
    // would otherwise keep the viewer alive after Ferrite is gone.
    std::process::exit(0);
}

/// Write one protocol line to Ferrite.
fn reply(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(line.as_bytes());
    let _ = out.flush();
}

/// Show `path` (bringing its window forward if it is already open), then acknowledge.
fn open(path: PathBuf, sort: SortKey, ascending: bool) {
    let mtm = MainThreadMarker::new().expect("main thread");
    let existing = WINDOWS.with(|w| {
        w.borrow()
            .iter()
            .find(|c| *c.ivars().path.borrow() == path)
            .cloned()
    });
    let c = match existing {
        Some(c) => c,
        None => {
            let c = ViewerWindow::new(mtm);
            WINDOWS.with(|w| w.borrow_mut().push(c.clone()));
            c.load(path);
            driver::test_leak();
            driver::test_leak_purgeable();
            c
        }
    };
    c.ivars().sort.set((sort, ascending));
    c.show();
    reply("ok\n");
}

// ---------------------------------------------------------------------------------------------
// Siblings (← →)
// ---------------------------------------------------------------------------------------------

/// The files before and after `current` in `dir` in the given sort. Folders and hidden files
/// are skipped (packages count as files). A `current` that is no longer there is placed by
/// name.
pub fn siblings(
    dir: &Path,
    current: &Path,
    key: SortKey,
    ascending: bool,
) -> (Option<PathBuf>, Option<PathBuf>) {
    let Ok(mut v) = list_dir(dir, &ListOptions { show_hidden: false }) else {
        return (None, None);
    };
    v.retain(|e| !e.flags.is_dir() || e.flags.is_package());
    sort_entries(&mut v, key, ascending);
    let (before, after) = match v.iter().position(|e| e.path == current) {
        Some(i) => (i, i + 1),
        None => {
            let name = current
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let i = v
                .iter()
                .position(|e| {
                    let o = finder_name_cmp(&e.name, &name);
                    if ascending { o.is_gt() } else { o.is_lt() }
                })
                .unwrap_or(v.len());
            (i, i)
        }
    };
    let prev = before.checked_sub(1).map(|i| v[i].path.clone());
    let next = v.get(after).map(|e| e.path.clone());
    (prev, next)
}

// ---------------------------------------------------------------------------------------------
// Deletion / replacement watch
// ---------------------------------------------------------------------------------------------

/// What identifies a file's current contents: device, inode, mtime (s, ns), size.
type Stamp = (u64, u64, i64, i64, u64);

fn stamp(p: &Path) -> Option<Stamp> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(p).ok()?;
    Some((m.dev(), m.ino(), m.mtime(), m.mtime_nsec(), m.size()))
}

fn watch_later() {
    let when = DispatchTime::NOW.time((WATCH_MS * 1_000_000) as i64);
    DispatchQueue::main().after(when, watch).ok();
}

/// Stat every shown file off the main thread; a vanished file shows "No longer available",
/// a replaced or rewritten one is shown again.
fn watch() {
    let paths: Vec<PathBuf> = WINDOWS.with(|w| {
        w.borrow()
            .iter()
            .map(|c| c.ivars().path.borrow().clone())
            .collect()
    });
    in_background(
        move || {
            paths
                .into_iter()
                .map(|p| (stamp(&p), p))
                .collect::<Vec<_>>()
        },
        |stamps| {
            for (now, path) in stamps {
                let shown = WINDOWS.with(|w| {
                    w.borrow()
                        .iter()
                        .find(|c| *c.ivars().path.borrow() == path)
                        .cloned()
                });
                let Some(c) = shown else { continue };
                if now == c.ivars().stamp.get() {
                    continue;
                }
                match now {
                    None => c.show_gone(),
                    Some(_) => c.load(path),
                }
            }
            watch_later();
        },
    );
}

// ---------------------------------------------------------------------------------------------
// Window
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
pub struct Ivars {
    window: OnceCell<Retained<NSWindow>>,
    area: OnceCell<Rc<PreviewArea>>,
    path: RefCell<PathBuf>,
    sort: Cell<(SortKey, bool)>,
    facts: RefCell<Facts>,
    stamp: Cell<Option<Stamp>>,
    /// A ← / → step is looking up the folder.
    stepping: Cell<bool>,
    items: RefCell<Vec<(&'static str, Retained<NSToolbarItem>)>>,
    open_with: RefCell<Option<Retained<NSButton>>>,
    /// PDF find bar (PDFView has no find bar of its own) and its search state.
    find_bar: OnceCell<Retained<NSView>>,
    find_field: OnceCell<Retained<NSSearchField>>,
    pdf_query: RefCell<String>,
    pdf_match: RefCell<Option<Retained<PDFSelection>>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "FerriteViewerWindow"]
    #[ivars = Ivars]
    pub struct ViewerWindow;

    unsafe impl NSObjectProtocol for ViewerWindow {}

    unsafe impl NSWindowDelegate for ViewerWindow {
        #[unsafe(method(windowWillClose:))]
        fn will_close(&self, _n: &NSNotification) {
            self.closed();
        }
    }

    unsafe impl NSToolbarDelegate for ViewerWindow {
        #[unsafe(method_id(toolbarDefaultItemIdentifiers:))]
        fn toolbar_default(&self, _tb: &NSToolbar) -> Retained<NSArray<NSString>> {
            toolbar_ids()
        }

        #[unsafe(method_id(toolbarAllowedItemIdentifiers:))]
        fn toolbar_allowed(&self, _tb: &NSToolbar) -> Retained<NSArray<NSString>> {
            toolbar_ids()
        }

        #[unsafe(method_id(toolbar:itemForItemIdentifier:willBeInsertedIntoToolbar:))]
        fn toolbar_item(
            &self,
            _tb: &NSToolbar,
            id: &NSString,
            _insert: bool,
        ) -> Option<Retained<NSToolbarItem>> {
            self.make_item(id)
        }
    }

    unsafe impl NSSharingServicePickerDelegate for ViewerWindow {}

    unsafe impl NSSharingServicePickerToolbarItemDelegate for ViewerWindow {
        #[unsafe(method_id(itemsForSharingServicePickerToolbarItem:))]
        fn share_items(&self, _item: &NSSharingServicePickerToolbarItem) -> Retained<NSArray> {
            // Asked for as soon as the toolbar is built, before a file is loaded.
            let path = self.ivars().path.borrow();
            if path.as_os_str().is_empty() {
                NSArray::new()
            } else {
                NSArray::from_retained_slice(&[file_url(&path).into_super().into_super()])
            }
        }
    }

    impl ViewerWindow {
        #[unsafe(method(zoomIn:))]
        fn zoom_in(&self, _s: Option<&AnyObject>) {
            self.zoom(Some(ZOOM_STEP));
        }
        #[unsafe(method(zoomOut:))]
        fn zoom_out(&self, _s: Option<&AnyObject>) {
            self.zoom(Some(1.0 / ZOOM_STEP));
        }
        #[unsafe(method(zoomActual:))]
        fn zoom_actual(&self, _s: Option<&AnyObject>) {
            self.zoom(None);
        }
        /// The preview switched what it shows (Office tabs): refresh the toolbar if it is ours.
        #[unsafe(method(previewContentChanged:))]
        fn preview_content_changed(&self, n: &NSNotification) {
            let ours = n
                .object()
                .and_then(|o| o.downcast::<NSView>().ok())
                .and_then(|v| v.window())
                .is_some_and(|w| std::ptr::eq(&*w, self.window()));
            if ours {
                self.update_tools();
            }
        }
        #[unsafe(method(zoomToFit:))]
        fn zoom_to_fit(&self, _s: Option<&AnyObject>) {
            self.zoom_fit();
        }
        #[unsafe(method(findText:))]
        fn find_text(&self, _s: Option<&AnyObject>) {
            self.find();
        }
        #[unsafe(method(findNext:))]
        fn find_next_action(&self, _s: Option<&AnyObject>) {
            self.find_again(false);
        }
        #[unsafe(method(findPrevious:))]
        fn find_previous_action(&self, _s: Option<&AnyObject>) {
            self.find_again(true);
        }
        /// The PDF find field changed (typing) or Return was pressed.
        #[unsafe(method(pdfFindChanged:))]
        fn pdf_find_changed(&self, _s: Option<&AnyObject>) {
            self.pdf_find(false);
        }
        #[unsafe(method(doneFind:))]
        fn done_find(&self, _s: Option<&AnyObject>) {
            self.show_find_bar(false);
        }
        #[unsafe(method(copy:))]
        fn copy(&self, _s: Option<&AnyObject>) {
            self.copy_item();
        }
        #[unsafe(method(copyItem:))]
        fn copy_toolbar(&self, _s: Option<&AnyObject>) {
            self.copy_item();
        }
        #[unsafe(method(openWithApp:))]
        fn open_with_app(&self, _s: Option<&AnyObject>) {
            self.open_with();
        }
        #[unsafe(method(showInFerrite:))]
        fn show_in_ferrite(&self, _s: Option<&AnyObject>) {
            self.reveal();
        }
        #[unsafe(method(nextFile:))]
        fn next_file(&self, _s: Option<&AnyObject>) {
            self.step(true);
        }
        #[unsafe(method(previousFile:))]
        fn previous_file(&self, _s: Option<&AnyObject>) {
            self.step(false);
        }
        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, item: &NSMenuItem) -> bool {
            item.action().is_none_or(|a| self.can(a))
        }
    }
);

fn toolbar_ids() -> Retained<NSArray<NSString>> {
    // SAFETY: NSToolbarFlexibleSpaceItemIdentifier is a valid constant.
    let flex = unsafe { NSToolbarFlexibleSpaceItemIdentifier };
    NSArray::from_retained_slice(&[
        ns(ZOOM_OUT),
        ns(ZOOM_IN),
        ns(ZOOM_ACTUAL),
        ns(ZOOM_FIT),
        flex.copy(),
        ns(FIND),
        ns(COPY),
        ns(SHARE),
        ns(OPEN_WITH),
        ns(REVEAL),
    ])
}

fn symbol(name: &str, label: &str) -> Option<Retained<NSImage>> {
    NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns(name), Some(&ns(label)))
}

/// Depth-first search of `v`'s subtree for the first view `pick` accepts.
/// Hidden subtrees (the Office viewer's other tab) are skipped.
fn find_view<T>(v: &NSView, depth: usize, pick: &dyn Fn(&NSView) -> Option<T>) -> Option<T> {
    if v.isHidden() {
        return None;
    }
    if let Some(t) = pick(v) {
        return Some(t);
    }
    if depth == 0 {
        return None;
    }
    v.subviews()
        .iter()
        .find_map(|s| find_view(&s, depth - 1, pick))
}

/// The app that opens `path` by default: (its path, its name without ".app").
fn default_app(path: &Path) -> Option<String> {
    let app = NSWorkspace::sharedWorkspace().URLForApplicationToOpenURL(&file_url(path))?;
    let p = url_path(&app)?;
    let name = display_name(&p);
    Some(name.strip_suffix(".app").unwrap_or(&name).to_string())
}

impl ViewerWindow {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars::default());
        // SAFETY: NSObject's init on a freshly allocated object.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.build();
        this
    }

    fn build(&self) {
        let mtm = self.mtm();
        // SAFETY: standard window creation; released-when-closed is turned off below.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(900.0, 640.0)),
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Miniaturizable
                    | NSWindowStyleMask::Resizable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: this controller keeps the window alive until it closes.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setMinSize(NSSize::new(360.0, 260.0));
        // The viewer shares Ferrite's bundle id: never save or restore window state for it.
        window.setRestorable(false);
        window.setDelegate(Some(ProtocolObject::from_ref(self)));
        // SAFETY: previewContentChanged: exists on self; removed in `closed`.
        unsafe {
            objc2_foundation::NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                self,
                sel!(previewContentChanged:),
                Some(&ns(preview_ui::CONTENT_CHANGED)),
                None,
            )
        };
        // Content: the preview, with the PDF find bar above it when shown.
        let container = NSView::new(mtm);
        let area = PreviewArea::for_viewer(mtm);
        let host = area.view();
        host.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        container.addSubview(&host);
        let (bar, field) = self.make_find_bar(mtm);
        container.addSubview(&bar);
        window.setContentView(Some(&container));
        host.setFrame(container.bounds());
        let _ = self.ivars().area.set(area);
        let _ = self.ivars().find_bar.set(bar);
        let _ = self.ivars().find_field.set(field);
        let tb = NSToolbar::initWithIdentifier(NSToolbar::alloc(mtm), &ns("FerriteViewerToolbar"));
        tb.setDisplayMode(NSToolbarDisplayMode::IconOnly);
        tb.setAllowsUserCustomization(false);
        tb.setDelegate(Some(ProtocolObject::from_ref(self)));
        window.setToolbar(Some(&tb));
        match WINDOWS.with(|w| w.borrow().last().cloned()) {
            Some(front) => {
                let f = front.window().frame();
                let top_left = NSPoint::new(f.origin.x, f.origin.y + f.size.height);
                window.cascadeTopLeftFromPoint(window.cascadeTopLeftFromPoint(top_left));
            }
            None => window.center(),
        }
        let _ = self.ivars().window.set(window);
    }

    fn window(&self) -> &NSWindow {
        self.ivars().window.get().expect("built")
    }

    fn area(&self) -> &Rc<PreviewArea> {
        self.ivars().area.get().expect("built")
    }

    fn show(&self) {
        let w = self.window();
        if background_mode() {
            w.orderBack(None);
            return;
        }
        let app = NSApplication::sharedApplication(self.mtm());
        app.activate();
        w.makeKeyAndOrderFront(None);
        // This first try may be declined while Ferrite is active. Ferrite yields activation to
        // us when it reads the `ok` that `open` sends right after this; ask again after that.
        let when = DispatchTime::NOW.time(300_000_000);
        DispatchQueue::main()
            .after(when, || {
                let mtm = MainThreadMarker::new().expect("main");
                let app = NSApplication::sharedApplication(mtm);
                if !app.isActive() {
                    app.activate();
                }
            })
            .ok();
    }

    /// Show `path` in this window.
    fn load(&self, path: PathBuf) {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        let w = self.window();
        w.setTitle(&ns(&name));
        w.setSubtitle(&ns(SUBTITLE));
        *self.ivars().path.borrow_mut() = path.clone();
        self.ivars().facts.replace(Facts::default());
        self.show_find_bar(false);
        let now = stamp(&path);
        self.ivars().stamp.set(now);
        if now.is_none() {
            self.show_gone();
            return;
        }
        self.update_tools();
        let me = Weak::from_retained(&self.retain());
        self.area().render(path, None, move |facts| {
            let Some(me) = me.load() else { return };
            if let Some(f) = facts {
                me.window().setSubtitle(&ns(&facts_line(&f)));
                *me.ivars().facts.borrow_mut() = f;
            }
            driver::note_loaded();
            me.focus_content();
            me.update_tools();
        });
    }

    /// The file was deleted, renamed away or ejected.
    fn show_gone(&self) {
        self.ivars().stamp.set(None);
        self.ivars().facts.replace(Facts::default());
        self.window().setSubtitle(&ns(SUBTITLE));
        self.area().show_message(GONE);
        self.update_tools();
    }

    fn closed(&self) {
        // SAFETY: removing ourselves as an observer.
        unsafe { objc2_foundation::NSNotificationCenter::defaultCenter().removeObserver(self) };
        self.area().clear();
        self.window().setDelegate(None);
        let left = WINDOWS.with(|w| {
            let mut w = w.borrow_mut();
            w.retain(|c| !std::ptr::eq(&**c, self));
            w.len()
        });
        super::util::release_later(self.retain());
        if left == 0 {
            say_closed();
            DispatchQueue::main().exec_async(|| std::process::exit(0));
        }
    }

    // ----- content queries -----

    fn content(&self) -> Retained<NSView> {
        self.area().view()
    }

    fn text_view(&self) -> Option<Retained<NSTextView>> {
        find_view(&self.content(), 8, &|v| {
            v.downcast_ref::<NSTextView>()
                .filter(|t| !t.isFieldEditor())
                .map(|t| t.retain())
        })
    }

    fn pdf_view(&self) -> Option<Retained<PDFView>> {
        find_view(&self.content(), 8, &|v| {
            v.downcast_ref::<PDFView>().map(|p| p.retain())
        })
    }

    fn zoom_scroll(&self) -> Option<Retained<NSScrollView>> {
        find_view(&self.content(), 8, &|v| {
            v.downcast_ref::<NSScrollView>()
                .filter(|s| s.allowsMagnification())
                .map(|s| s.retain())
        })
    }

    fn can_zoom(&self) -> bool {
        self.pdf_view().is_some() || self.zoom_scroll().is_some()
    }

    fn can_find(&self) -> bool {
        self.pdf_view().is_some() || self.text_view().is_some_and(|t| t.usesFindBar())
    }

    /// Typing in the find bar must not step to another file.
    fn editing_text(&self) -> bool {
        self.window()
            .firstResponder()
            .and_then(|r| r.downcast::<NSTextView>().ok())
            .is_some_and(|t| t.isFieldEditor())
    }

    fn can(&self, action: Sel) -> bool {
        let gone = self.ivars().stamp.get().is_none();
        if action == sel!(zoomIn:)
            || action == sel!(zoomOut:)
            || action == sel!(zoomActual:)
            || action == sel!(zoomToFit:)
        {
            self.can_zoom()
        } else if action == sel!(findText:)
            || action == sel!(findNext:)
            || action == sel!(findPrevious:)
        {
            self.can_find()
        } else if action == sel!(nextFile:) || action == sel!(previousFile:) {
            !self.editing_text()
        } else if action == sel!(copy:) || action == sel!(copyItem:) || action == sel!(openWithApp:)
        {
            !gone
        } else {
            true
        }
    }

    /// Give the text (or PDF) keyboard focus so ⌘F, ⌘G, ⌘C and zoom keys reach it.
    fn focus_content(&self) {
        let target = self
            .text_view()
            .map(Retained::into_super)
            .map(Retained::into_super)
            .or_else(|| self.pdf_view().map(Retained::into_super));
        if let Some(t) = target {
            self.window().makeFirstResponder(Some(&t));
        }
    }

    // ----- toolbar -----

    fn make_item(&self, id: &NSString) -> Option<Retained<NSToolbarItem>> {
        let mtm = self.mtm();
        let id_s = id.to_string();
        if id_s == SHARE {
            let it = NSSharingServicePickerToolbarItem::initWithItemIdentifier(
                NSSharingServicePickerToolbarItem::alloc(mtm),
                id,
            );
            it.setDelegate(Some(ProtocolObject::from_ref(self)));
            it.setLabel(&ns("Share"));
            return Some(Retained::into_super(it));
        }
        let (key, image, label, action) = match id_s.as_str() {
            ZOOM_OUT => (
                ZOOM_OUT,
                "minus.magnifyingglass",
                "Zoom Out",
                sel!(zoomOut:),
            ),
            ZOOM_IN => (ZOOM_IN, "plus.magnifyingglass", "Zoom In", sel!(zoomIn:)),
            ZOOM_ACTUAL => (
                ZOOM_ACTUAL,
                "1.magnifyingglass",
                "Actual Size",
                sel!(zoomActual:),
            ),
            ZOOM_FIT => (
                ZOOM_FIT,
                "arrow.up.left.and.down.right.magnifyingglass",
                "Zoom to Fit",
                sel!(zoomToFit:),
            ),
            FIND => (FIND, "magnifyingglass", "Find", sel!(findText:)),
            COPY => (COPY, "doc.on.doc", "Copy", sel!(copyItem:)),
            OPEN_WITH => (OPEN_WITH, "", "Open", sel!(openWithApp:)),
            REVEAL => (REVEAL, "", "Show in Ferrite", sel!(showInFerrite:)),
            _ => return None,
        };
        let it = NSToolbarItem::initWithItemIdentifier(NSToolbarItem::alloc(mtm), id);
        it.setLabel(&ns(label));
        it.setToolTip(Some(&ns(label)));
        it.setAutovalidates(false);
        if image.is_empty() {
            // A text button that truncates in the middle instead of widening the toolbar.
            // SAFETY: self implements `action` and outlives the button.
            let b = unsafe {
                NSButton::buttonWithTitle_target_action(
                    &ns(label),
                    Some(self.as_ref()),
                    Some(action),
                    mtm,
                )
            };
            b.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
            b.setContentCompressionResistancePriority_forOrientation(
                250.0,
                NSLayoutConstraintOrientation::Horizontal,
            );
            b.widthAnchor()
                .constraintLessThanOrEqualToConstant(220.0)
                .setActive(true);
            it.setView(Some(&b));
            if key == OPEN_WITH {
                *self.ivars().open_with.borrow_mut() = Some(b);
            }
        } else {
            it.setImage(symbol(image, label).as_deref());
            // SAFETY: self implements `action` and outlives the toolbar.
            unsafe {
                it.setTarget(Some(self.as_ref()));
                it.setAction(Some(action));
            }
            it.setBordered(true);
        }
        self.ivars().items.borrow_mut().push((key, it.clone()));
        Some(it)
    }

    /// Enable only what this file's renderer supports; name the default app.
    fn update_tools(&self) {
        for (key, it) in self.ivars().items.borrow().iter() {
            let on = match *key {
                ZOOM_OUT | ZOOM_IN | ZOOM_ACTUAL | ZOOM_FIT => self.can_zoom(),
                FIND => self.can_find(),
                COPY => self.can(sel!(copyItem:)),
                _ => true,
            };
            it.setEnabled(on);
        }
        if let Some(b) = self.ivars().open_with.borrow().as_ref() {
            let app = self
                .ivars()
                .stamp
                .get()
                .and_then(|_| default_app(&self.ivars().path.borrow()));
            let title = match &app {
                Some(a) => format!("Open with {a}"),
                None => "Open".to_string(),
            };
            b.setTitle(&ns(&title));
            b.setToolTip(Some(&ns(&title)));
            b.setEnabled(app.is_some());
        }
    }

    fn enabled_tools(&self) -> Vec<&'static str> {
        let mut v: Vec<&'static str> = self
            .ivars()
            .items
            .borrow()
            .iter()
            .filter(|(k, it)| *k != OPEN_WITH && *k != REVEAL && it.isEnabled())
            .map(|(k, _)| *k)
            .collect();
        if self
            .ivars()
            .open_with
            .borrow()
            .as_ref()
            .is_some_and(|b| b.isEnabled())
        {
            v.push(OPEN_WITH);
        }
        v.push(REVEAL);
        v
    }

    /// Test driver: the zoomable content's state. `zoom`: magnification, fit mode, the content
    /// area's size and the document's frame inside it (x, y, w, h; points, y up). `pdf`: scale
    /// factor, auto-scaling, the PDF view's size and the first page's frame in it.
    fn test_zoom_json(&self) -> String {
        let zoom = match self.zoom_scroll() {
            Some(sv) => {
                let doc = sv
                    .documentView()
                    .map(|d| sv.convertRect_fromView(d.bounds(), Some(&d)))
                    .unwrap_or(NSRect::ZERO);
                let c = sv.frame().size;
                format!(
                    "{{\"magnification\":{:.4},\"fit\":{},\"view\":[{:.1},{:.1}],\"doc\":[{:.1},{:.1},{:.1},{:.1}]}}",
                    sv.magnification(),
                    preview_ui::zoom::is_fit(&sv),
                    c.width,
                    c.height,
                    doc.origin.x,
                    doc.origin.y,
                    doc.size.width,
                    doc.size.height
                )
            }
            None => "null".into(),
        };
        let pdf = match self.pdf_view() {
            Some(p) => {
                // SAFETY: PDFView getters on the main thread.
                let (scale, auto, page, pages) = unsafe {
                    let page = p
                        .document()
                        .and_then(|d| d.pageAtIndex(0))
                        .map(|pg| p.convertRect_fromPage(pg.boundsForBox(objc2_pdf_kit::PDFDisplayBox::CropBox), &pg))
                        .unwrap_or(NSRect::ZERO);
                    let pages = p.document().map_or(0, |d| d.pageCount());
                    (p.scaleFactor(), p.autoScales(), page, pages)
                };
                let s = p.frame().size;
                format!(
                    "{{\"scale\":{scale:.4},\"auto\":{auto},\"pages\":{pages},\"view\":[{:.1},{:.1}],\"page\":[{:.1},{:.1},{:.1},{:.1}]}}",
                    s.width, s.height, page.origin.x, page.origin.y, page.size.width, page.size.height
                )
            }
            None => "null".into(),
        };
        format!("\"zoom\":{zoom},\"pdf\":{pdf}")
    }

    // ----- actions -----

    /// `factor` multiplies the zoom; `None` is Actual Size.
    fn zoom(&self, factor: Option<f64>) {
        if let Some(pdf) = self.pdf_view() {
            // SAFETY: PDFView's zoomIn:/zoomOut:/setAutoScales:/setScaleFactor: on the main thread.
            unsafe {
                match factor {
                    Some(f) if f > 1.0 => {
                        let _: () = msg_send![&*pdf, zoomIn: None::<&AnyObject>];
                    }
                    Some(_) => {
                        let _: () = msg_send![&*pdf, zoomOut: None::<&AnyObject>];
                    }
                    None => {
                        let _: () = msg_send![&*pdf, setAutoScales: false];
                        let _: () = msg_send![&*pdf, setScaleFactor: 1.0f64];
                    }
                }
            }
        } else if let Some(sv) = self.zoom_scroll() {
            // The user's zoom stays from now on (no refit on resize); content smaller than the
            // window stays centred.
            preview_ui::zoom::set_fit(&sv, false);
            let m = match factor {
                Some(f) => sv.magnification() * f,
                None => 1.0,
            };
            sv.setMagnification(m.clamp(sv.minMagnification(), sv.maxMagnification()));
        }
    }

    /// Back to fitting the window: PDF (and pages) auto-scale again; images and other zoom
    /// views refit and follow the window's size.
    fn zoom_fit(&self) {
        if let Some(pdf) = self.pdf_view() {
            // SAFETY: PDFView's setAutoScales: on the main thread.
            let _: () = unsafe { msg_send![&*pdf, setAutoScales: true] };
        } else if let Some(sv) = self.zoom_scroll() {
            preview_ui::zoom::set_fit(&sv, true);
        }
    }

    fn find(&self) {
        if self.pdf_view().is_some() {
            self.show_find_bar(true);
            if let Some(f) = self.ivars().find_field.get() {
                self.window().makeFirstResponder(Some(f));
            }
            return;
        }
        let Some(tv) = self.text_view() else { return };
        self.window().makeFirstResponder(Some(&tv));
        let sender = NSMenuItem::new(self.mtm());
        sender.setTag(NSTextFinderAction::ShowFindInterface.0);
        // SAFETY: the sender is an object with a tag, as performTextFinderAction: expects.
        unsafe { tv.performTextFinderAction(Some(&sender)) };
    }

    /// ⌘G / ⇧⌘G: the PDF find bar's next match, or the text view's own find bar.
    fn find_again(&self, backwards: bool) {
        if self.pdf_view().is_some() {
            self.show_find_bar(true);
            self.pdf_find(backwards);
            return;
        }
        let Some(tv) = self.text_view() else { return };
        let sender = NSMenuItem::new(self.mtm());
        sender.setTag(if backwards {
            NSTextFinderAction::PreviousMatch.0
        } else {
            NSTextFinderAction::NextMatch.0
        });
        // SAFETY: the sender is an object with a tag, as performTextFinderAction: expects.
        unsafe { tv.performTextFinderAction(Some(&sender)) };
    }

    fn make_find_bar(&self, mtm: MainThreadMarker) -> (Retained<NSView>, Retained<NSSearchField>) {
        let w = 900.0;
        let bar = NSView::initWithFrame(
            NSView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w, FIND_BAR_H)),
        );
        bar.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewMinYMargin,
        );
        let field = NSSearchField::initWithFrame(
            NSSearchField::alloc(mtm),
            NSRect::new(NSPoint::new(10.0, 5.0), NSSize::new(w - 100.0, 24.0)),
        );
        field.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        field.setPlaceholderString(Some(&ns("Find in PDF")));
        // SAFETY: self implements the actions and outlives its window's views.
        let done = unsafe {
            field.setTarget(Some(self.as_ref()));
            field.setAction(Some(sel!(pdfFindChanged:)));
            NSButton::buttonWithTitle_target_action(
                &ns("Done"),
                Some(self.as_ref()),
                Some(sel!(doneFind:)),
                mtm,
            )
        };
        done.setFrame(NSRect::new(
            NSPoint::new(w - 82.0, 3.0),
            NSSize::new(72.0, 28.0),
        ));
        done.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinXMargin);
        bar.addSubview(&field);
        bar.addSubview(&done);
        bar.setHidden(true);
        (bar, field)
    }

    /// Show or hide the PDF find bar, giving the preview the rest of the window.
    fn show_find_bar(&self, on: bool) {
        let (Some(bar), Some(field)) = (self.ivars().find_bar.get(), self.ivars().find_field.get())
        else {
            return;
        };
        if !on {
            self.ivars().pdf_match.replace(None);
            self.ivars().pdf_query.borrow_mut().clear();
            field.setStringValue(&ns(""));
            if let Some(pdf) = self.pdf_view() {
                // SAFETY: clearing the selection we set.
                unsafe { pdf.setCurrentSelection(None) };
            }
        }
        if bar.isHidden() != on {
            return;
        }
        let Some(container) = self.window().contentView() else {
            return;
        };
        let b = container.bounds();
        let bar_h = if on { FIND_BAR_H } else { 0.0 };
        bar.setFrame(NSRect::new(
            NSPoint::new(0.0, b.size.height - FIND_BAR_H),
            NSSize::new(b.size.width, FIND_BAR_H),
        ));
        bar.setHidden(!on);
        self.area().view().setFrame(NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(b.size.width, b.size.height - bar_h),
        ));
    }

    /// Find the field's text in the PDF (case-insensitive): a new query starts from the top
    /// (or the bottom, backwards); the same query goes to the next match, wrapping at the end.
    /// Returns the selected text.
    fn pdf_find(&self, backwards: bool) -> Option<String> {
        let pdf = self.pdf_view()?;
        // SAFETY: plain getter on the main thread.
        let doc = unsafe { pdf.document() }?;
        let query = self.ivars().find_field.get()?.stringValue().to_string();
        if query.is_empty() {
            self.ivars().pdf_match.replace(None);
            self.ivars().pdf_query.borrow_mut().clear();
            // SAFETY: clearing the selection we set.
            unsafe { pdf.setCurrentSelection(None) };
            return None;
        }
        let fresh = *self.ivars().pdf_query.borrow() != query;
        *self.ivars().pdf_query.borrow_mut() = query.clone();
        let mut opts = NSStringCompareOptions::CaseInsensitiveSearch;
        if backwards {
            opts |= NSStringCompareOptions::BackwardsSearch;
        }
        let from = if fresh {
            None
        } else {
            self.ivars().pdf_match.borrow().clone()
        };
        let q = ns(&query);
        // SAFETY: synchronous PDFKit search on the main thread; `from` belongs to `doc`.
        let mut found =
            unsafe { doc.findString_fromSelection_withOptions(&q, from.as_deref(), opts) };
        if found.is_none() && from.is_some() {
            // Past the last match: wrap around.
            // SAFETY: as above.
            found = unsafe { doc.findString_fromSelection_withOptions(&q, None, opts) };
        }
        if let Some(sel) = &found {
            // SAFETY: a selection of this view's document.
            unsafe {
                pdf.setCurrentSelection(Some(sel));
                pdf.goToSelection(sel);
            }
        }
        self.ivars().pdf_match.replace(found.clone());
        // SAFETY: plain getter.
        found
            .and_then(|s| unsafe { s.string() })
            .map(|s| s.to_string())
    }

    /// Test driver: (bar shown, query, matched text, (page index, x, y) of the match).
    fn find_state(&self) -> (bool, String, String, Option<(usize, f64, f64)>) {
        let shown = self.ivars().find_bar.get().is_some_and(|b| !b.isHidden());
        let query = self.ivars().pdf_query.borrow().clone();
        let m = self.ivars().pdf_match.borrow().clone();
        // SAFETY: plain getters on a live selection and its document.
        let (text, at) = unsafe {
            match (m, self.pdf_view().and_then(|p| p.document())) {
                (Some(sel), Some(doc)) => {
                    let text = sel.string().map(|s| s.to_string()).unwrap_or_default();
                    let at = sel.pages().firstObject().map(|page| {
                        let r = sel.boundsForPage(&page);
                        (doc.indexForPage(&page), r.origin.x, r.origin.y)
                    });
                    (text, at)
                }
                _ => (String::new(), None),
            }
        };
        (shown, query, text, at)
    }

    /// Copy the selected text if there is any, else the file itself (as Finder's ⌘C does).
    fn copy_item(&self) {
        if let Some(tv) = self.text_view()
            && tv.selectedRange().length > 0
        {
            // SAFETY: NSTextView implements copy:.
            unsafe {
                let _: () = msg_send![&*tv, copy: None::<&AnyObject>];
            }
            return;
        }
        let path = self.ivars().path.borrow().clone();
        let pb = NSPasteboard::generalPasteboard();
        pb.clearContents();
        let url: Retained<ProtocolObject<dyn NSPasteboardWriting>> =
            ProtocolObject::from_retained(file_url(&path));
        pb.writeObjects(&NSArray::from_retained_slice(&[url]));
    }

    fn open_with(&self) {
        let path = self.ivars().path.borrow().clone();
        if background_mode() {
            driver::record_open(&path);
        } else {
            NSWorkspace::sharedWorkspace().openURL(&file_url(&path));
        }
    }

    /// Show in Ferrite: Ferrite selects the file in its front window (and comes forward).
    fn reveal(&self) {
        reply(&encode_reveal(&self.ivars().path.borrow()));
        if background_mode() {
            return;
        }
        // SAFETY: getppid has no preconditions.
        let parent = unsafe { libc::getppid() };
        if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(parent) {
            NSApplication::sharedApplication(self.mtm()).yieldActivationToApplication(&app);
        }
    }

    /// ← / →: the previous or next file of the folder in Ferrite's sort.
    fn step(&self, forward: bool) {
        if self.ivars().stepping.get() {
            return;
        }
        let current = self.ivars().path.borrow().clone();
        let Some(dir) = current.parent().map(Path::to_path_buf) else {
            return;
        };
        let (key, asc) = self.ivars().sort.get();
        self.ivars().stepping.set(true);
        let me = Weak::from_retained(&self.retain());
        in_background(
            move || siblings(&dir, &current, key, asc),
            move |(prev, next)| {
                let Some(me) = me.load() else { return };
                me.ivars().stepping.set(false);
                if let Some(p) = if forward { next } else { prev } {
                    me.load(p);
                }
            },
        );
    }

    fn busy(&self) -> bool {
        self.ivars().stepping.get() || self.area().is_rendering()
    }
}

// ---------------------------------------------------------------------------------------------
// Menu
// ---------------------------------------------------------------------------------------------

fn build_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
    use super::menu::{item, sep, submenu};
    let cmd = NSEventModifierFlags::Command;
    let none = NSEventModifierFlags::empty();
    let i = |t: &str, a: Sel, k: &str, m: NSEventModifierFlags| item(mtm, t, Some(a), k, m);
    let bar = NSMenu::new(mtm);
    submenu(
        mtm,
        &bar,
        "Ferrite Viewer",
        vec![
            i("Hide Ferrite Viewer", sel!(hide:), "h", cmd),
            i(
                "Hide Others",
                sel!(hideOtherApplications:),
                "h",
                cmd | NSEventModifierFlags::Option,
            ),
            i("Show All", sel!(unhideAllApplications:), "", none),
            sep(mtm),
            i("Quit Ferrite Viewer", sel!(terminate:), "q", cmd),
        ],
    );
    submenu(
        mtm,
        &bar,
        "File",
        vec![
            i("Open with Default App", sel!(openWithApp:), "o", cmd),
            i("Show in Ferrite", sel!(showInFerrite:), "r", cmd),
            sep(mtm),
            i("Close", sel!(performClose:), "w", cmd),
        ],
    );
    submenu(
        mtm,
        &bar,
        "Edit",
        vec![
            i("Copy", sel!(copy:), "c", cmd),
            i("Select All", sel!(selectAll:), "a", cmd),
            sep(mtm),
            i("Find…", sel!(findText:), "f", cmd),
            i("Find Next", sel!(findNext:), "g", cmd),
            i(
                "Find Previous",
                sel!(findPrevious:),
                "g",
                cmd | NSEventModifierFlags::Shift,
            ),
        ],
    );
    submenu(
        mtm,
        &bar,
        "View",
        vec![
            i("Zoom In", sel!(zoomIn:), "+", cmd),
            i("Zoom Out", sel!(zoomOut:), "-", cmd),
            i("Actual Size", sel!(zoomActual:), "0", cmd),
            i("Zoom to Fit", sel!(zoomToFit:), "9", cmd),
        ],
    );
    submenu(
        mtm,
        &bar,
        "Go",
        vec![
            i("Previous File", sel!(previousFile:), "\u{F702}", none),
            i("Next File", sel!(nextFile:), "\u{F703}", none),
        ],
    );
    let window = submenu(
        mtm,
        &bar,
        "Window",
        vec![i("Minimize", sel!(performMiniaturize:), "m", cmd)],
    );
    NSApplication::sharedApplication(mtm).setWindowsMenu(Some(&window));
    bar
}

// ---------------------------------------------------------------------------------------------
// Test driver
// ---------------------------------------------------------------------------------------------

mod driver {
    use super::{ViewerWindow, WINDOWS, open};
    use dispatch2::{DispatchQueue, DispatchTime, MainThreadBound};
    use fs_core::SortKey;
    use objc2::DefinedClass;
    use objc2::rc::Retained;
    use objc2_foundation::MainThreadMarker;
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::time::Instant;

    thread_local! {
        static OPENED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
        static WAIT_T0: Cell<Option<Instant>> = const { Cell::new(None) };
        static LOADED_EPOCH: Cell<f64> = const { Cell::new(0.0) };
    }

    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

    thread_local! {
        /// Memory kept on purpose by `test_leak`.
        static LEAKED: RefCell<Vec<Box<[u8]>>> = const { RefCell::new(Vec::new()) };
    }

    /// Test only (background mode): `FERRITE_VIEWER_TEST_LEAK_KB=n` keeps n KiB per file opened
    /// (in 64 KiB malloc blocks), so memory checks can prove they catch a leak of that size.
    pub fn test_leak() {
        if !crate::ui::util::background_mode() {
            return;
        }
        let Some(kb) = std::env::var("FERRITE_VIEWER_TEST_LEAK_KB")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
        else {
            return;
        };
        LEAKED.with(|l| {
            let mut l = l.borrow_mut();
            for _ in 0..kb / 64 {
                l.push(vec![0x5A; 64 << 10].into_boxed_slice());
            }
        });
    }

    /// Test only (background mode): `FERRITE_VIEWER_TEST_LEAK_PURGEABLE_KB=n` keeps one n KiB
    /// block from malloc's purgeable zone, left non-volatile and written to, on every k-th file
    /// opened (`FERRITE_VIEWER_TEST_LEAK_EVERY=k`, default 1). That is where and how CoreGraphics
    /// kept a decoded image per open before the fix, and it is memory the live heap does not
    /// count, so memory checks can prove they catch that kind of retention.
    pub fn test_leak_purgeable() {
        unsafe extern "C" {
            fn malloc_default_purgeable_zone() -> *mut libc::malloc_zone_t;
        }
        thread_local! {
            static OPENS: Cell<usize> = const { Cell::new(0) };
        }
        if !crate::ui::util::background_mode() {
            return;
        }
        let var = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<usize>().ok());
        let Some(kb) = var("FERRITE_VIEWER_TEST_LEAK_PURGEABLE_KB") else {
            return;
        };
        let every = var("FERRITE_VIEWER_TEST_LEAK_EVERY").unwrap_or(1).max(1);
        let opens = OPENS.with(|o| o.replace(o.get() + 1) + 1);
        let Some(bytes) = kb.checked_mul(1024).filter(|b| *b > 0 && opens.is_multiple_of(every)) else {
            return;
        };
        // SAFETY: the zone pointer comes from malloc; the block is `bytes` long when not null,
        // and is never freed.
        unsafe {
            let block = libc::malloc_zone_malloc(malloc_default_purgeable_zone(), bytes);
            if !block.is_null() {
                std::ptr::write_bytes(block.cast::<u8>(), 0x5A, bytes);
            }
        }
    }

    /// Benchmarks: when the last file finished rendering (Unix seconds). Test driver only.
    pub fn note_loaded() {
        if ACTIVE.load(std::sync::atomic::Ordering::Relaxed) {
            LOADED_EPOCH.with(|t| t.set(super::super::testdriver::epoch_now()));
        }
    }

    /// Set when a test script runs in this viewer.
    static ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    /// Background mode never launches other apps; record instead.
    pub fn record_open(p: &Path) {
        OPENED.with(|o| o.borrow_mut().push(p.to_string_lossy().into_owned()));
    }

    pub fn start_if_requested() {
        START.get_or_init(Instant::now);
        let Some(script) = std::env::var_os("FERRITE_TEST_SCRIPT") else {
            return;
        };
        // Test mode only, like Ferrite's own driver.
        if !super::background_mode() {
            return;
        }
        ACTIVE.store(true, std::sync::atomic::Ordering::Relaxed);
        let cmds: VecDeque<String> = std::fs::read_to_string(script)
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(String::from)
            .collect();
        schedule(cmds, 600);
    }

    fn schedule(cmds: VecDeque<String>, ms: u64) {
        let mtm = MainThreadMarker::new().expect("main thread");
        let bound = MainThreadBound::new(cmds, mtm);
        let when = DispatchTime::NOW.time((ms * 1_000_000) as i64);
        DispatchQueue::main()
            .after(when, move || {
                let mtm = MainThreadMarker::new().expect("main");
                let mut cmds = bound.into_inner(mtm);
                let Some(c) = cmds.pop_front() else { return };
                // Like `read_stdin`: commands arrive without events.
                let next = match objc2::rc::autoreleasepool(|_| run(&c)) {
                    Some(ms) => ms,
                    None => {
                        cmds.push_front(c);
                        20
                    }
                };
                schedule(cmds, next);
            })
            .ok();
    }

    fn front() -> Option<Retained<ViewerWindow>> {
        WINDOWS.with(|w| {
            let w = w.borrow();
            w.iter()
                .find(|c| c.window().isKeyWindow())
                .or_else(|| w.last())
                .cloned()
        })
    }

    /// Run one command; `None` holds it (it is retried shortly).
    fn run(cmd: &str) -> Option<u64> {
        let (verb, arg) = cmd.split_once(' ').unwrap_or((cmd, ""));
        let w = front();
        match verb {
            "wait" => return Some(arg.parse().unwrap_or(300)),
            "quit" => std::process::exit(0),
            // ⌘Q's path: NSApp terminate (Ferrite must see `closed`).
            "viewerquit" => {
                let mtm = MainThreadMarker::new().expect("main");
                objc2_app_kit::NSApplication::sharedApplication(mtm).terminate(None);
            }
            "viewerfind" => {
                if let Some(w) = w {
                    w.find();
                    if let Some(f) = w.ivars().find_field.get() {
                        f.setStringValue(&crate::ui::util::ns(arg));
                    }
                    w.pdf_find(false);
                }
            }
            "viewerfindnext" | "viewerfindprev" => {
                if let Some(w) = w {
                    w.find_again(verb == "viewerfindprev");
                }
            }
            "viewerwait" => {
                let t0 = WAIT_T0.with(|t| {
                    let t0 = t.get().unwrap_or_else(Instant::now);
                    t.set(Some(t0));
                    t0
                });
                let busy = w.as_ref().is_none_or(|w| w.busy());
                if busy && t0.elapsed().as_secs() < 10 {
                    return None;
                }
                WAIT_T0.with(|t| t.set(None));
                return Some(100);
            }
            "viewerdump" => dump(arg, w.as_deref(), ""),
            "mark" => dump(arg, None, ""),
            "viewernext" => {
                if let Some(w) = w {
                    w.step(true);
                }
            }
            "viewerprev" => {
                if let Some(w) = w {
                    w.step(false);
                }
            }
            "vieweropen" => open(PathBuf::from(arg), SortKey::Name, true),
            "viewerclose" => {
                if let Some(w) = w {
                    w.window().performClose(None);
                }
            }
            // viewerresize <w> <h>: resize the window's content area (as dragging its corner).
            "viewerresize" => {
                if let Some(w) = w {
                    let mut it = arg.split_whitespace().filter_map(|v| v.parse::<f64>().ok());
                    if let (Some(cw), Some(ch)) = (it.next(), it.next()) {
                        w.window().setContentSize(objc2_foundation::NSSize::new(cw, ch));
                        if let Some(v) = w.window().contentView() {
                            v.layoutSubtreeIfNeeded();
                        }
                    }
                }
            }
            // viewertab <n>: pick segment n of the preview's tab control (Office Pages/Reading).
            "viewertab" => {
                if let Some(w) = w
                    && let Some(seg) = super::find_view(&w.content(), 8, &|v| {
                        v.downcast_ref::<objc2_app_kit::NSSegmentedControl>().map(objc2::Message::retain)
                    })
                {
                    seg.setSelectedSegment(arg.parse().unwrap_or(0));
                    // SAFETY: the control's own action and target.
                    unsafe {
                        let _ = seg.sendAction_to(seg.action(), seg.target().as_deref());
                    }
                }
            }
            // viewerzoom in|out|actual|fit: the toolbar's zoom buttons.
            "viewerzoom" => {
                if let Some(w) = w {
                    match arg {
                        "fit" => w.zoom_fit(),
                        "in" => w.zoom(Some(super::ZOOM_STEP)),
                        "out" => w.zoom(Some(1.0 / super::ZOOM_STEP)),
                        _ => w.zoom(None),
                    }
                }
            }
            "viewerbutton" => {
                if let Some(w) = w {
                    match arg {
                        "reveal" => w.reveal(),
                        "openwith" => w.open_with(),
                        _ => {}
                    }
                }
            }
            _ => dump(&format!("unknown command: {cmd}"), None, ""),
        }
        Some(300)
    }

    fn json_str(s: &str) -> String {
        let mut o = String::from("\"");
        for c in s.chars() {
            match c {
                '"' => o.push_str("\\\""),
                '\\' => o.push_str("\\\\"),
                '\n' => o.push_str("\\n"),
                c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
                c => o.push(c),
            }
        }
        o.push('"');
        o
    }

    fn list(v: &[String]) -> String {
        v.iter().map(|s| json_str(s)).collect::<Vec<_>>().join(",")
    }

    fn dump(label: &str, w: Option<&ViewerWindow>, extra: &str) {
        let ms = START.get_or_init(Instant::now).elapsed().as_millis();
        let windows = WINDOWS.with(|w| w.borrow().len());
        let ledger = super::super::testdriver::ledger();
        let mb = |bytes: u64| bytes as f64 / (1024.0 * 1024.0);
        let mut line = format!(
            "{{\"label\":{},\"process\":\"viewer\",\"pid\":{},\"ms\":{ms},\"windows\":{windows},\"footprint_mb\":{:.1},\"live_mb\":{:.1},\"mapped_mb\":{:.1}",
            json_str(label),
            std::process::id(),
            super::super::testdriver::footprint_mb(),
            super::super::testdriver::live_mb(),
            mb(crate::big_alloc::mapped_bytes() as u64),
        );
        // Left out when the kernel ledger can't be read, so memory checks fail loudly.
        if let Some(l) = ledger {
            line.push_str(&format!(
                ",\"purgeable_nonvolatile_mb\":{:.1},\"purgeable_volatile_mb\":{:.1},\"graphics_mb\":{:.1}",
                mb(l.purgeable_nonvolatile),
                mb(l.purgeable_volatile),
                mb(l.graphics),
            ));
        }
        let opened = OPENED.with(|o| std::mem::take(&mut *o.borrow_mut()));
        line.push_str(&format!(",\"opened\":[{}]", list(&opened)));
        if let Some(w) = w {
            let area = w.area();
            let facts: Vec<String> = w
                .ivars()
                .facts
                .borrow()
                .0
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect();
            let tools: Vec<String> = w.enabled_tools().iter().map(|s| s.to_string()).collect();
            line.push_str(&format!(
                ",\"file\":{},\"title\":{},\"subtitle\":{},\"renderer\":{},\"message\":{},\"facts\":[{}],\"tools\":[{}],\"sort\":{}",
                json_str(&w.ivars().path.borrow().to_string_lossy()),
                json_str(&w.window().title().to_string()),
                json_str(&w.window().subtitle().to_string()),
                json_str(&area.renderer()),
                json_str(&area.message().unwrap_or_default()),
                list(&facts),
                list(&tools),
                json_str(&format!("{:?}", w.ivars().sort.get())),
            ));
            line.push_str(&format!(
                ",\"render_ms\":{:.1},\"loaded_epoch\":{:.4}",
                area.render_ms(),
                LOADED_EPOCH.with(|t| t.get())
            ));
            line.push_str(&format!(",{}", w.test_zoom_json()));
            let (shown, query, text, at) = w.find_state();
            line.push_str(&format!(
                ",\"find\":{{\"shown\":{shown},\"query\":{},\"match\":{},\"at\":{}}}",
                json_str(&query),
                json_str(&text),
                at.map_or("null".into(), |(p, x, y)| format!("[{p},{x:.1},{y:.1}]")),
            ));
        }
        if !extra.is_empty() {
            line.push(',');
            line.push_str(extra);
        }
        line.push('}');
        let out = std::env::var_os("FERRITE_TEST_OUT")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/dev/stderr"));
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(out)
        {
            // One write per line, so lines from Ferrite and its viewer never interleave.
            let _ = f.write_all(format!("{line}\n").as_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(s: (Option<PathBuf>, Option<PathBuf>)) -> (Option<String>, Option<String>) {
        let n =
            |p: Option<PathBuf>| p.map(|p| p.file_name().unwrap().to_string_lossy().into_owned());
        (n(s.0), n(s.1))
    }

    fn folder() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        for (name, size) in [
            ("1.md", 30),
            ("2.txt", 10),
            ("3.csv", 20),
            (".2c-hidden", 1),
        ] {
            std::fs::write(d.path().join(name), vec![b'x'; size]).unwrap();
        }
        std::fs::create_dir(d.path().join("2b-folder")).unwrap();
        d
    }

    fn s(v: &str) -> Option<String> {
        Some(v.to_string())
    }

    #[test]
    fn siblings_skip_folders_and_hidden_files() {
        let d = folder();
        let cur = d.path().join("2.txt");
        assert_eq!(
            names(siblings(d.path(), &cur, SortKey::Name, true)),
            (s("1.md"), s("3.csv"))
        );
        assert_eq!(
            names(siblings(d.path(), &cur, SortKey::Name, false)),
            (s("3.csv"), s("1.md"))
        );
    }

    #[test]
    fn siblings_stop_at_the_ends() {
        let d = folder();
        let first = d.path().join("1.md");
        assert_eq!(
            names(siblings(d.path(), &first, SortKey::Name, true)),
            (None, s("2.txt"))
        );
        let last = d.path().join("3.csv");
        assert_eq!(
            names(siblings(d.path(), &last, SortKey::Name, true)),
            (s("2.txt"), None)
        );
    }

    #[test]
    fn siblings_follow_the_given_sort() {
        let d = folder();
        // Sizes: 2.txt 10, 3.csv 20, 1.md 30.
        let cur = d.path().join("3.csv");
        assert_eq!(
            names(siblings(d.path(), &cur, SortKey::Size, true)),
            (s("2.txt"), s("1.md"))
        );
        assert_eq!(
            names(siblings(d.path(), &cur, SortKey::Size, false)),
            (s("1.md"), s("2.txt"))
        );
    }

    #[test]
    fn siblings_of_a_vanished_file_use_its_name_position() {
        let d = folder();
        let gone = d.path().join("2a.md");
        assert_eq!(
            names(siblings(d.path(), &gone, SortKey::Name, true)),
            (s("2.txt"), s("3.csv"))
        );
        assert_eq!(
            names(siblings(d.path(), &gone, SortKey::Name, false)),
            (s("3.csv"), s("2.txt"))
        );
    }
}

/// The window subtitle before a file's facts are known.
const SUBTITLE: &str = "Ferrite Viewer";

/// The renderer's facts as the window subtitle: the pane's label/value pairs, in its order, on
/// one line (for a 3D model: triangles, objects, bounding-box size in mm, units).
fn facts_line(f: &Facts) -> String {
    let parts: Vec<String> = f
        .0
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| if k.is_empty() { v.clone() } else { format!("{k} {v}") })
        .collect();
    if parts.is_empty() {
        SUBTITLE.into()
    } else {
        parts.join("  ·  ")
    }
}

#[cfg(test)]
mod facts_tests {
    use super::{Facts, facts_line};

    #[test]
    fn facts_line_matches_the_pane_pairs() {
        let f = Facts(vec![
            ("Triangles".into(), "12,480".into()),
            ("Objects".into(), "1".into()),
            ("Size (mm)".into(), "42.0 × 18.5 × 7.2".into()),
            ("Units".into(), "".into()),
        ]);
        assert_eq!(
            facts_line(&f),
            "Triangles 12,480  ·  Objects 1  ·  Size (mm) 42.0 × 18.5 × 7.2"
        );
        assert_eq!(facts_line(&Facts::default()), "Ferrite Viewer");
    }
}
