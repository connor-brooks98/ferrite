//! One window per disk tool: a filter row, an outline of groups with checkboxes, and a footer
//! with Put Back, Empty Trash and the main action. A window computes when it opens (off the
//! main thread) and drops everything when it closes, so the tools cost nothing otherwise.

use super::disk_tools::{self, Computed, Filters, Scope, bytes};
use super::ring_view::{Arc as RingArc, Center, RingView};
use super::util::{background_mode, display_name, ns};
use crate::model::ToolKind;
use disktools::{Checklist, CleanupHistory, GroupState, Item, KindFilter, TidyMove, TidyResult};
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, NSObject, ProtocolObject};
use objc2::{ClassType, DefinedClass, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSBackingStoreType, NSButton, NSControlTextEditingDelegate, NSFont,
    NSColor, NSImageView, NSTableViewDataSource, NSTableViewDelegate,
    NSOutlineView, NSOutlineViewDataSource, NSOutlineViewDelegate, NSPopUpButton, NSScrollView,
    NSSlider, NSTableColumn, NSTableViewStyle, NSTextField, NSView, NSWindow, NSWindowDelegate,
    NSWindowStyleMask,
};
use objc2_foundation::{
    MainThreadMarker, NSInteger, NSNotification, NSNumber, NSObjectProtocol, NSPoint, NSRect,
    NSSize,
};
use std::cell::{Cell, OnceCell, RefCell};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const W: f64 = 860.0;
const H: f64 = 580.0;
const LARGE_STOPS: [u64; 7] = [
    10_000_000,
    50_000_000,
    100_000_000,
    250_000_000,
    500_000_000,
    1_000_000_000,
    5_000_000_000,
];
const DUP_STOPS: [u64; 5] = [100_000, 1_000_000, 10_000_000, 100_000_000, 1_000_000_000];
const AGES: [(Option<u32>, &str); 5] = [
    (None, "Any age"),
    (Some(30), "Not modified for 30 days"),
    (Some(90), "Not modified for 90 days"),
    (Some(365), "Not modified for a year"),
    (Some(730), "Not modified for 2 years"),
];

pub struct ToolIvars {
    kind: ToolKind,
    context: RefCell<PathBuf>,
    window: OnceCell<Retained<NSWindow>>,
    outline: OnceCell<Retained<NSOutlineView>>,
    summary: OnceCell<Retained<NSTextField>>,
    status: OnceCell<Retained<NSTextField>>,
    slider_label: OnceCell<Retained<NSTextField>>,
    scope_popup: OnceCell<Retained<NSPopUpButton>>,
    kind_popup: OnceCell<Retained<NSPopUpButton>>,
    age_popup: OnceCell<Retained<NSPopUpButton>>,
    slider: OnceCell<Retained<NSSlider>>,
    secondary: OnceCell<Retained<NSButton>>,
    primary: OnceCell<Retained<NSButton>>,
    spinner: OnceCell<Retained<objc2_app_kit::NSProgressIndicator>>,
    /// When the user first asked for the results being computed (for an honest total time).
    scan_started: Cell<Option<std::time::Instant>>,
    scanned: Arc<std::sync::atomic::AtomicU64>,
    dup_progress: RefCell<Arc<disktools::DupProgress>>,
    /// A file picked on the map (the main button acts on it when nothing is ticked).
    map_chosen: RefCell<Option<Item>>,
    list: RefCell<Checklist>,
    sets: RefCell<Vec<Vec<Item>>>,
    plan: RefCell<Vec<TidyMove>>,
    note: RefCell<String>,
    /// Shown ahead of the next scan's status (what the last action did).
    pending: RefCell<Option<String>>,
    // Large Files' map (built only for that tool; blocks exist only while the map is shown).
    scroll: OnceCell<Retained<NSScrollView>>,
    map_box: OnceCell<Retained<NSView>>,
    ring: OnceCell<Retained<RingView>>,
    ring_list: OnceCell<Retained<objc2_app_kit::NSTableView>>,
    /// (title, value) labels of the four stat cards under the ring.
    cards: OnceCell<Vec<(Retained<NSTextField>, Retained<NSTextField>)>>,
    /// The shown volume's space and whether the ring is at its top (read off the main thread).
    usage: Cell<Option<(disktools::DiskSpace, bool)>>,
    /// The list is Free Up Space's quick look (computed again once the index is ready).
    quick: Cell<bool>,
    /// This scan replaces the quick look: carry the user's ticks and unticks over exactly.
    carry_exact: Cell<bool>,
    /// A confirmation is open: the quick look isn't swapped under it.
    alert_open: Cell<bool>,
    ring_kids: RefCell<Vec<disktools::RingChild>>,
    ring_segs: RefCell<Vec<disktools::RingSeg>>,
    /// The segment list shows what's inside "Other".
    other_open: Cell<bool>,
    crumb: OnceCell<Retained<NSTextField>>,
    map_up: OnceCell<Retained<NSButton>>,
    map_seg: OnceCell<Retained<objc2_app_kit::NSSegmentedControl>>,
    map_on: Cell<bool>,
    map_root: RefCell<Option<PathBuf>>,
    map_top: RefCell<Option<PathBuf>>,
    ring_menu_child: RefCell<Option<disktools::RingChild>>,
    map_gen: Cell<u64>,
    map_busy: Cell<bool>,
    filters: RefCell<Filters>,
    busy: Cell<bool>,
    generation: Cell<u64>,
    cancel: RefCell<Arc<AtomicBool>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "FerriteToolWindowController"]
    #[ivars = ToolIvars]
    pub struct ToolWindowController;

    unsafe impl NSObjectProtocol for ToolWindowController {}
    unsafe impl NSControlTextEditingDelegate for ToolWindowController {}

    unsafe impl NSWindowDelegate for ToolWindowController {
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _n: &NSNotification) {
            self.closed();
        }
    }

    unsafe impl NSOutlineViewDataSource for ToolWindowController {
        #[unsafe(method(outlineView:numberOfChildrenOfItem:))]
        fn number_of_children(&self, _ov: &NSOutlineView, item: Option<&AnyObject>) -> NSInteger {
            self.children_count(item.and_then(key))
        }

        #[unsafe(method_id(outlineView:child:ofItem:))]
        fn child(&self, _ov: &NSOutlineView, index: NSInteger, item: Option<&AnyObject>) -> Retained<AnyObject> {
            obj(self.child_key(index as usize, item.and_then(key)))
        }

        #[unsafe(method(outlineView:sortDescriptorsDidChange:))]
        fn sort_changed(&self, ov: &NSOutlineView, _old: &objc2_foundation::NSArray<objc2_foundation::NSSortDescriptor>) {
            if let Some(d) = ov.sortDescriptors().firstObject() {
                let key = d.key().map(|k| k.to_string()).unwrap_or_default();
                self.sort_items(&key, d.ascending());
            }
        }

        #[unsafe(method(outlineView:isItemExpandable:))]
        fn expandable(&self, _ov: &NSOutlineView, item: &AnyObject) -> bool {
            key(item).is_some_and(|k| decode(k).1.is_none())
        }
    }

    unsafe impl NSTableViewDataSource for ToolWindowController {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn ring_rows(&self, _t: &objc2_app_kit::NSTableView) -> NSInteger {
            self.ring_rows_list().len() as NSInteger
        }
    }

    unsafe impl NSTableViewDelegate for ToolWindowController {
        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn ring_cell(&self, _t: &objc2_app_kit::NSTableView, col: Option<&NSTableColumn>, row: NSInteger) -> Option<Retained<NSView>> {
            col.and_then(|c| self.ring_row_cell(c, row as usize))
        }
    }

    unsafe impl NSOutlineViewDelegate for ToolWindowController {
        #[unsafe(method_id(outlineView:viewForTableColumn:item:))]
        fn view_for(&self, _ov: &NSOutlineView, col: Option<&NSTableColumn>, item: &AnyObject) -> Option<Retained<NSView>> {
            col.and_then(|c| key(item).and_then(|k| self.cell(c, k)))
        }

        #[unsafe(method(outlineViewSelectionDidChange:))]
        fn selection_changed(&self, _n: &NSNotification) {
            self.update_primary();
        }
    }

    impl ToolWindowController {
        #[unsafe(method(toolCheck:))]
        fn tool_check(&self, sender: &NSButton) {
            self.toggle_key(sender.tag() as u64);
        }

        #[unsafe(method(toolFilter:))]
        fn tool_filter(&self, _sender: Option<&AnyObject>) {
            self.read_filters();
            self.rescan();
        }

        #[unsafe(method(toolRescan:))]
        fn tool_rescan(&self, _sender: Option<&AnyObject>) {
            self.rescan();
        }

        #[unsafe(method(toolMode:))]
        fn tool_mode(&self, sender: &objc2_app_kit::NSSegmentedControl) {
            self.set_map_mode(sender.selectedSegment() == 1);
        }

        #[unsafe(method(toolMapUp:))]
        fn tool_map_up(&self, _sender: Option<&AnyObject>) {
            self.map_go_up();
        }

        #[unsafe(method(toolMapReveal:))]
        fn tool_map_reveal(&self, _sender: Option<&AnyObject>) {
            if let Some(c) = self.ivars().ring_menu_child.borrow().clone() {
                self.reveal_path(c.path);
            }
        }

        #[unsafe(method(toolMapTrash:))]
        fn tool_map_trash(&self, _sender: Option<&AnyObject>) {
            let c = self.ivars().ring_menu_child.borrow().clone();
            if let Some(c) = c {
                self.trash_child(&c, false);
            }
        }

        #[unsafe(method(ringRowClicked:))]
        fn ring_row_clicked(&self, _sender: Option<&AnyObject>) {
            if let Some(t) = self.ivars().ring_list.get() {
                let r = t.clickedRow();
                if r >= 0 {
                    self.ring_row(r as usize);
                }
            }
        }

        #[unsafe(method(ringRowReveal:))]
        fn ring_row_reveal(&self, _sender: Option<&AnyObject>) {
            if let Some(c) = self.clicked_row_child() {
                self.reveal_path(c.path);
            }
        }

        #[unsafe(method(ringRowTrash:))]
        fn ring_row_trash(&self, _sender: Option<&AnyObject>) {
            if let Some(c) = self.clicked_row_child() {
                self.trash_child(&c, false);
            }
        }

        #[unsafe(method(toolPrimary:))]
        fn tool_primary(&self, _sender: Option<&AnyObject>) {
            self.primary(false);
        }

        #[unsafe(method(toolSecondary:))]
        fn tool_secondary(&self, _sender: Option<&AnyObject>) {
            self.secondary();
        }

        #[unsafe(method(toolReveal:))]
        fn tool_reveal(&self, _sender: Option<&AnyObject>) {
            self.reveal();
        }

        #[unsafe(method(emptyTrash:))]
        fn empty_trash_action(&self, _sender: Option<&AnyObject>) {
            self.empty_trash(false);
        }

        /// ⌘Z in a tool window puts the last cleanup back (or undoes the last tidy).
        #[unsafe(method(undo:))]
        fn undo_action(&self, _sender: Option<&AnyObject>) {
            self.secondary();
        }
    }
);

fn key(o: &AnyObject) -> Option<u64> {
    o.downcast_ref::<NSNumber>().map(|n| n.unsignedLongLongValue())
}
fn obj(k: u64) -> Retained<AnyObject> {
    NSNumber::new_u64(k).into_super().into_super().into()
}
/// Outline rows are numbers: group g is (g+1)<<32; item i of group g adds i+1.
fn encode(g: usize, i: Option<usize>) -> u64 {
    ((g as u64 + 1) << 32) | i.map_or(0, |i| i as u64 + 1)
}
fn decode(k: u64) -> (usize, Option<usize>) {
    let g = (k >> 32) as usize - 1;
    let i = (k & 0xffff_ffff) as usize;
    (g, (i > 0).then(|| i - 1))
}

thread_local! {
    static OPEN: RefCell<Vec<Retained<ToolWindowController>>> = const { RefCell::new(Vec::new()) };
}

/// Open (or bring back and rescan) the window for `kind`. `context` is the folder the user was
/// in (the "this folder" scope).
pub fn open(mtm: MainThreadMarker, kind: ToolKind, context: PathBuf) -> Retained<ToolWindowController> {
    if let Some(w) = find(kind) {
        if let Some(p) = w.ivars().scope_popup.get()
            && let Some(item) = p.itemAtIndex(2)
        {
            item.setTitle(&ns(&format!("“{}”", display_name(&context))));
        }
        *w.ivars().context.borrow_mut() = context;
        w.show();
        w.rescan();
        return w;
    }
    let w = ToolWindowController::new(mtm, kind, context);
    OPEN.with(|o| o.borrow_mut().push(w.clone()));
    w.show();
    w.rescan();
    w
}

pub fn find(kind: ToolKind) -> Option<Retained<ToolWindowController>> {
    OPEN.with(|o| o.borrow().iter().find(|w| w.ivars().kind == kind).cloned())
}

/// The index just became ready: swap Free Up Space's quick look for the full results.
pub fn index_ready() {
    if let Some(w) = find(ToolKind::FreeUpSpace) {
        w.swap_quick_look();
    }
}

/// The most recently opened tool window (for the test driver).
pub fn front() -> Option<Retained<ToolWindowController>> {
    OPEN.with(|o| o.borrow().last().cloned())
}

/// True while any tool window is still computing or acting.
pub fn any_busy() -> bool {
    OPEN.with(|o| {
        o.borrow()
            .iter()
            .any(|w| w.ivars().busy.get() || w.ivars().map_busy.get())
    })
}

impl ToolWindowController {
    fn new(mtm: MainThreadMarker, kind: ToolKind, context: PathBuf) -> Retained<Self> {
        let filters = Filters {
            scope: if kind == ToolKind::Duplicates {
                Scope::Home
            } else {
                Scope::Mac
            },
            kind: KindFilter::Any,
            age_days: None,
            min_bytes: if kind == ToolKind::Duplicates {
                DUP_STOPS[1]
            } else {
                LARGE_STOPS[2]
            },
        };
        let this = Self::alloc(mtm).set_ivars(ToolIvars {
            kind,
            context: RefCell::new(context),
            window: OnceCell::new(),
            outline: OnceCell::new(),
            summary: OnceCell::new(),
            status: OnceCell::new(),
            slider_label: OnceCell::new(),
            scope_popup: OnceCell::new(),
            kind_popup: OnceCell::new(),
            age_popup: OnceCell::new(),
            slider: OnceCell::new(),
            secondary: OnceCell::new(),
            primary: OnceCell::new(),
            spinner: OnceCell::new(),
            scan_started: Cell::new(None),
            scanned: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            dup_progress: RefCell::new(Arc::new(disktools::DupProgress::default())),
            map_chosen: RefCell::new(None),
            list: RefCell::new(Checklist::default()),
            sets: RefCell::new(Vec::new()),
            plan: RefCell::new(Vec::new()),
            note: RefCell::new(String::new()),
            pending: RefCell::new(None),
            scroll: OnceCell::new(),
            map_box: OnceCell::new(),
            ring: OnceCell::new(),
            ring_list: OnceCell::new(),
            cards: OnceCell::new(),
            usage: Cell::new(None),
            quick: Cell::new(false),
            carry_exact: Cell::new(false),
            alert_open: Cell::new(false),
            ring_kids: RefCell::new(Vec::new()),
            ring_segs: RefCell::new(Vec::new()),
            other_open: Cell::new(false),
            crumb: OnceCell::new(),
            map_up: OnceCell::new(),
            map_seg: OnceCell::new(),
            map_on: Cell::new(false),
            map_root: RefCell::new(None),
            map_top: RefCell::new(None),
            ring_menu_child: RefCell::new(None),
            map_gen: Cell::new(0),
            map_busy: Cell::new(false),
            filters: RefCell::new(filters),
            busy: Cell::new(false),
            generation: Cell::new(0),
            cancel: RefCell::new(Arc::new(AtomicBool::new(false))),
        });
        // SAFETY: NSObject's init.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.build();
        this
    }

    fn label(&self, text: &str, frame: NSRect, size: f64, bold: bool) -> Retained<NSTextField> {
        let t = NSTextField::labelWithString(&ns(text), self.mtm());
        t.setFrame(frame);
        let font = if bold {
            NSFont::boldSystemFontOfSize(size)
        } else {
            NSFont::systemFontOfSize(size)
        };
        t.setFont(Some(&font));
        t.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingTail);
        t
    }

    fn button(&self, title: &str, action: objc2::runtime::Sel, frame: NSRect) -> Retained<NSButton> {
        // SAFETY: self implements the action and outlives the button (it owns the window).
        let b = unsafe {
            NSButton::buttonWithTitle_target_action(&ns(title), Some(self), Some(action), self.mtm())
        };
        b.setFrame(frame);
        b
    }

    fn popup(&self, items: &[&str], frame: NSRect) -> Retained<NSPopUpButton> {
        let p = NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(self.mtm()), frame, false);
        for i in items {
            p.addItemWithTitle(&ns(i));
        }
        // SAFETY: as for buttons.
        unsafe {
            p.setTarget(Some(self));
            p.setAction(Some(sel!(toolFilter:)));
        }
        p
    }

    fn build(&self) {
        let mtm = self.mtm();
        let kind = self.ivars().kind;
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable;
        // Fit the screen: never wider or taller than its visible area.
        let frame = objc2_app_kit::NSScreen::mainScreen(mtm).map_or(
            NSRect::new(NSPoint::new(160.0, 160.0), NSSize::new(W, H)),
            |sc| {
                let v = sc.visibleFrame();
                let w = W.min(v.size.width - 40.0);
                let h = H.min(v.size.height - 60.0);
                NSRect::new(
                    NSPoint::new(v.origin.x + (v.size.width - w) / 2.0, v.origin.y + (v.size.height - h) / 2.0),
                    NSSize::new(w, h),
                )
            },
        );
        // SAFETY: standard window construction on the main thread.
        let win = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(NSPoint::new(160.0, 160.0), NSSize::new(W, H)),
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: the controller keeps the window alive until it's closed.
        unsafe { win.setReleasedWhenClosed(false) };
        win.setTitle(&ns(kind.title()));
        // The filter row (and Rescan at the right) must fit at the smallest size.
        win.setMinSize(NSSize::new(if kind == ToolKind::LargeFiles { 720.0 } else { 640.0 }, 400.0));
        win.setDelegate(Some(ProtocolObject::from_ref(self)));
        let content = win.contentView().expect("content view");
        let top = NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewMinYMargin;
        let top_right = NSAutoresizingMaskOptions::ViewMinXMargin | NSAutoresizingMaskOptions::ViewMinYMargin;

        let summary_w = if kind == ToolKind::LargeFiles { W - 200.0 } else { W - 40.0 };
        let summary = self.label("", NSRect::new(NSPoint::new(20.0, H - 40.0), NSSize::new(summary_w, 22.0)), 15.0, true);
        summary.setAutoresizingMask(top);
        content.addSubview(&summary);

        // Filter row.
        let y = H - 76.0;
        let mut x = 20.0;
        let ctx_name = display_name(&self.ivars().context.borrow());
        match kind {
            ToolKind::LargeFiles | ToolKind::Duplicates => {
                let scopes: Vec<String> = if kind == ToolKind::LargeFiles {
                    vec!["This Mac".into(), "Home".into(), format!("“{ctx_name}”")]
                } else {
                    vec!["Home".into(), "This Mac".into(), format!("“{ctx_name}”")]
                };
                let refs: Vec<&str> = scopes.iter().map(String::as_str).collect();
                let p = self.popup(&refs, NSRect::new(NSPoint::new(x, y), NSSize::new(120.0, 26.0)));
                p.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinYMargin);
                content.addSubview(&p);
                let _ = self.ivars().scope_popup.set(p);
                x += 126.0;
                if kind == ToolKind::LargeFiles {
                    let labels: Vec<&str> = KindFilter::ALL.iter().map(|k| k.label()).collect();
                    let p = self.popup(&labels, NSRect::new(NSPoint::new(x, y), NSSize::new(116.0, 26.0)));
                    p.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinYMargin);
                    content.addSubview(&p);
                    let _ = self.ivars().kind_popup.set(p);
                    x += 122.0;
                    let ages: Vec<&str> = AGES.iter().map(|a| a.1).collect();
                    let p = self.popup(&ages, NSRect::new(NSPoint::new(x, y), NSSize::new(150.0, 26.0)));
                    p.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinYMargin);
                    content.addSubview(&p);
                    let _ = self.ivars().age_popup.set(p);
                    x += 156.0;
                }
                let stops = self.stops();
                let at = stops
                    .iter()
                    .position(|s| *s == self.ivars().filters.borrow().min_bytes)
                    .unwrap_or(0);
                // SAFETY: as for buttons.
                let s = unsafe {
                    NSSlider::sliderWithValue_minValue_maxValue_target_action(
                        at as f64,
                        0.0,
                        (stops.len() - 1) as f64,
                        Some(self),
                        Some(sel!(toolFilter:)),
                        mtm,
                    )
                };
                s.setFrame(NSRect::new(NSPoint::new(x, y), NSSize::new(90.0, 26.0)));
                s.setNumberOfTickMarks(stops.len() as NSInteger);
                s.setAllowsTickMarkValuesOnly(true);
                s.setContinuous(false);
                s.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinYMargin);
                content.addSubview(&s);
                let _ = self.ivars().slider.set(s);
                x += 94.0;
                let l = self.label("", NSRect::new(NSPoint::new(x, y + 4.0), NSSize::new(90.0, 18.0)), 12.0, false);
                l.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinYMargin);
                content.addSubview(&l);
                let _ = self.ivars().slider_label.set(l);
            }
            ToolKind::TidyDownloads => {
                let l = self.label(
                    &format!(
                        "Sorts the loose files in {} into kind folders. Folders and downloads in progress stay put.",
                        super::results::location_text(&disk_tools::downloads_dir().join("x"))
                    ),
                    NSRect::new(NSPoint::new(x, y + 4.0), NSSize::new(W - 160.0, 18.0)),
                    12.0,
                    false,
                );
                l.setAutoresizingMask(top);
                content.addSubview(&l);
            }
            ToolKind::FreeUpSpace => {
                let l = self.label(
                    "Everything goes to the Trash, so you can put it back. “Your call” items are never ticked for you.",
                    NSRect::new(NSPoint::new(x, y + 4.0), NSSize::new(W - 160.0, 18.0)),
                    12.0,
                    false,
                );
                l.setAutoresizingMask(top);
                content.addSubview(&l);
            }
        }
        let rescan = self.button("Rescan", sel!(toolRescan:), NSRect::new(NSPoint::new(W - 110.0, y), NSSize::new(90.0, 28.0)));
        rescan.setAutoresizingMask(top_right);
        content.addSubview(&rescan);

        // The list.
        let ov = NSOutlineView::new(mtm);
        ov.setStyle(NSTableViewStyle::Inset);
        ov.setUsesAlternatingRowBackgroundColors(true);
        ov.setAllowsMultipleSelection(true);
        ov.setRowHeight(22.0);
        // Columns fit the window; the last one takes up (or gives back) the slack.
        ov.setColumnAutoresizingStyle(
            objc2_app_kit::NSTableViewColumnAutoresizingStyle::LastColumnOnlyAutoresizingStyle,
        );
        for (id, title, width) in [
            ("check", "", 28.0),
            ("name", "Name", 260.0),
            ("size", "Size", 80.0),
            ("modified", "Date Modified", 150.0),
            ("detail", if kind == ToolKind::TidyDownloads { "Moves to" } else { "Details" }, 240.0),
        ] {
            let col = NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), &ns(id));
            col.setTitle(&ns(title));
            col.setWidth(width);
            col.setMinWidth(40.0);
            if id == "check" {
                col.setMinWidth(28.0);
                col.setMaxWidth(28.0);
            }
            if matches!(id, "name" | "size" | "modified") {
                let proto = objc2_foundation::NSSortDescriptor::sortDescriptorWithKey_ascending(
                    Some(&ns(id)),
                    id == "name",
                );
                col.setSortDescriptorPrototype(Some(&proto));
            }
            ov.addTableColumn(&col);
            if id == "name" {
                // SAFETY: col was just added to ov.
                unsafe { ov.setOutlineTableColumn(Some(&col)) };
            }
        }
        // SAFETY: self owns the window, so it outlives the outline.
        unsafe {
            ov.setDataSource(Some(ProtocolObject::from_ref(self)));
            ov.setDelegate(Some(ProtocolObject::from_ref(self)));
            ov.setTarget(Some(self));
            ov.setDoubleAction(Some(sel!(toolReveal:)));
        }
        let scroll = NSScrollView::initWithFrame(
            NSScrollView::alloc(mtm),
            NSRect::new(NSPoint::new(20.0, 56.0), NSSize::new(W - 40.0, H - 144.0)),
        );
        scroll.setDocumentView(Some(&ov));
        scroll.setHasVerticalScroller(true);
        scroll.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
        content.addSubview(&scroll);
        if kind == ToolKind::LargeFiles {
            self.build_map(&content, scroll.frame());
        }
        let _ = self.ivars().scroll.set(scroll);

        // Footer.
        let spinner = objc2_app_kit::NSProgressIndicator::initWithFrame(
            objc2_app_kit::NSProgressIndicator::alloc(mtm),
            NSRect::new(NSPoint::new(20.0, 21.0), NSSize::new(16.0, 16.0)),
        );
        spinner.setStyle(objc2_app_kit::NSProgressIndicatorStyle::Spinning);
        spinner.setControlSize(objc2_app_kit::NSControlSize::Small);
        spinner.setDisplayedWhenStopped(false);
        spinner.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMaxYMargin);
        content.addSubview(&spinner);
        let _ = self.ivars().spinner.set(spinner);
        let status = self.label("", NSRect::new(NSPoint::new(42.0, 20.0), NSSize::new(W - 622.0, 18.0)), 12.0, false);
        status.setTextColor(Some(&objc2_app_kit::NSColor::secondaryLabelColor()));
        status.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewMaxYMargin);
        content.addSubview(&status);
        let right = NSAutoresizingMaskOptions::ViewMinXMargin | NSAutoresizingMaskOptions::ViewMaxYMargin;
        let tidy = kind == ToolKind::TidyDownloads;
        let mut bx = W - 20.0;
        let mut add = |title: &str, action, width: f64| {
            bx -= width;
            let b = self.button(title, action, NSRect::new(NSPoint::new(bx, 14.0), NSSize::new(width, 30.0)));
            b.setAutoresizingMask(right);
            content.addSubview(&b);
            bx -= 8.0;
            b
        };
        let primary = add(if tidy { "Tidy Downloads" } else { "Move to Trash…" }, sel!(toolPrimary:), 190.0);
        primary.setKeyEquivalent(&ns("\r"));
        if !tidy {
            add("Empty Trash…", sel!(emptyTrash:), 112.0);
        }
        let secondary = add(if tidy { "Undo Tidy" } else { "Put Back" }, sel!(toolSecondary:), 90.0);
        add("Show in Ferrite", sel!(toolReveal:), 124.0);

        win.setFrame_display(frame, false);
        let _ = self.ivars().window.set(win);
        let _ = self.ivars().outline.set(ov);
        let _ = self.ivars().summary.set(summary);
        let _ = self.ivars().status.set(status);
        let _ = self.ivars().secondary.set(secondary);
        let _ = self.ivars().primary.set(primary);
        self.update_slider_label();
        self.update_primary();
        self.update_secondary();
    }

    fn stops(&self) -> &'static [u64] {
        if self.ivars().kind == ToolKind::Duplicates {
            &DUP_STOPS
        } else {
            &LARGE_STOPS
        }
    }

    fn window(&self) -> &NSWindow {
        self.ivars().window.get().expect("built")
    }

    fn show(&self) {
        if background_mode() {
            self.window().orderBack(None);
        } else {
            self.window().makeKeyAndOrderFront(None);
        }
    }

    fn closed(&self) {
        self.ivars().cancel.borrow().store(true, Ordering::Relaxed);
        self.ivars().generation.set(self.ivars().generation.get() + 1);
        self.ivars().busy.set(false);
        self.ivars().scan_started.set(None);
        *self.ivars().list.borrow_mut() = Checklist::default();
        self.ivars().sets.borrow_mut().clear();
        self.ivars().plan.borrow_mut().clear();
        self.ivars().map_gen.set(self.ivars().map_gen.get() + 1);
        self.ivars().map_busy.set(false);
        if let Some(r) = self.ivars().ring.get() {
            r.clear();
        }
        self.ivars().ring_kids.borrow_mut().clear();
        self.ivars().ring_segs.borrow_mut().clear();
        let me = self.retain();
        OPEN.with(|o| o.borrow_mut().retain(|w| !std::ptr::eq(&**w, &*me)));
        super::util::release_later(me);
        // Hand the freed result pages back to macOS once the window is gone.
        dispatch2::DispatchQueue::main().exec_async(super::index_service::return_free_memory);
    }

    pub fn close(&self) {
        self.window().close();
    }

    fn set_status(&self, s: &str) {
        if let Some(l) = self.ivars().status.get() {
            l.setStringValue(&ns(s));
            l.setToolTip(None); // the scan ticker re-adds its "catching up" explanation
        }
    }

    fn update_slider_label(&self) {
        if let Some(l) = self.ivars().slider_label.get() {
            l.setStringValue(&ns(&format!("At least {}", bytes(self.ivars().filters.borrow().min_bytes))));
        }
    }

    fn update_secondary(&self) {
        let Some(b) = self.ivars().secondary.get() else { return };
        let enabled = if self.ivars().kind == ToolKind::TidyDownloads {
            disk_tools::load_last_tidy().is_some()
        } else {
            !CleanupHistory::load(&disk_tools::history_file()).is_empty()
        };
        b.setEnabled(enabled);
    }

    fn read_filters(&self) {
        let iv = self.ivars();
        let mut f = iv.filters.borrow_mut();
        if let Some(p) = iv.scope_popup.get() {
            let i = p.indexOfSelectedItem();
            f.scope = match (iv.kind, i) {
                (_, 2) => Scope::Folder,
                (ToolKind::LargeFiles, 1) | (ToolKind::Duplicates, 0) => Scope::Home,
                _ => Scope::Mac,
            };
        }
        if let Some(p) = iv.kind_popup.get() {
            f.kind = KindFilter::ALL[(p.indexOfSelectedItem().max(0) as usize).min(KindFilter::ALL.len() - 1)];
        }
        if let Some(p) = iv.age_popup.get() {
            f.age_days = AGES[(p.indexOfSelectedItem().max(0) as usize).min(AGES.len() - 1)].0;
        }
        if let Some(s) = iv.slider.get() {
            let stops = self.stops();
            f.min_bytes = stops[(s.doubleValue().round().max(0.0) as usize).min(stops.len() - 1)];
        }
        drop(f);
        self.update_slider_label();
    }

    /// Compute the tool's list again, off the main thread.
    pub fn rescan(&self) {
        let iv = self.ivars();
        if iv.map_on.get() {
            *iv.map_root.borrow_mut() = None;
            *iv.map_top.borrow_mut() = None;
            self.compute_map();
        }
        iv.cancel.borrow().store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        *iv.cancel.borrow_mut() = cancel.clone();
        let generation = iv.generation.get() + 1;
        iv.generation.set(generation);
        iv.busy.set(true);
        iv.carry_exact.set(iv.quick.replace(false));
        if iv.scan_started.get().is_none() {
            iv.scan_started.set(Some(std::time::Instant::now()));
        }
        iv.scanned.store(0, Ordering::Relaxed);
        let dupes = Arc::new(disktools::DupProgress::default());
        *iv.dup_progress.borrow_mut() = dupes.clone();
        if let Some(sp) = iv.spinner.get() {
            // SAFETY: a nil sender is allowed.
            unsafe { sp.startAnimation(None) };
        }
        self.tick_progress(generation);
        let kind = iv.kind;
        let filters = iv.filters.borrow().clone();
        let context = iv.context.borrow().clone();
        let progress = disk_tools::Progress {
            scanned: iv.scanned.clone(),
            dupes,
            // Partial results go to the main thread, to this window if it's still on this scan.
            partial: Box::new(move |c: Computed| {
                let bound = std::sync::Mutex::new(Some(c));
                dispatch2::DispatchQueue::main().exec_async(move || {
                    if let (Some(w), Some(c)) = (find(kind), bound.lock().unwrap().take()) {
                        w.apply_partial(generation, c);
                    }
                });
            }),
        };
        let weak = Weak::from_retained(&self.retain());
        super::content::in_background(
            move || match kind {
                ToolKind::LargeFiles => disk_tools::compute_large(&filters, &context, &cancel, &progress),
                ToolKind::Duplicates => disk_tools::compute_dupes(&filters, &context, &cancel, &progress),
                ToolKind::FreeUpSpace => disk_tools::compute_freeup(&cancel, &progress),
                ToolKind::TidyDownloads => disk_tools::compute_tidy(),
            },
            move |c: Computed| {
                let Some(w) = weak.load() else { return };
                if w.ivars().generation.get() != generation {
                    return; // closed, or a newer scan replaced this one
                }
                w.ivars().busy.set(false);
                if let Some(sp) = w.ivars().spinner.get() {
                    // SAFETY: a nil sender is allowed.
                    unsafe { sp.stopAnimation(None) };
                }
                w.replace_list(c.list);
                *w.ivars().sets.borrow_mut() = c.sets;
                *w.ivars().plan.borrow_mut() = c.plan;
                *w.ivars().note.borrow_mut() = c.note.clone();
                w.reload();
                let secs = w
                    .ivars()
                    .scan_started
                    .take()
                    .map_or(0.0, |t| t.elapsed().as_secs_f64());
                let n = w.ivars().list.borrow().len();
                let took = format!("Found {n} item{} in {secs:.1} s.", plural(n));
                let first = w.ivars().pending.borrow_mut().take().unwrap_or(took);
                w.set_status(&[first, c.note].join(" "));
                w.ivars().quick.set(c.quick);
                w.swap_quick_look(); // the index may have become ready while the quick look ran
            },
        );
    }

    /// Results so far, while the scan runs. Ticks made meanwhile are kept.
    fn apply_partial(&self, generation: u64, c: Computed) {
        if self.ivars().generation.get() != generation || !self.ivars().busy.get() {
            return;
        }
        self.replace_list(c.list);
        if !c.note.is_empty() {
            *self.ivars().note.borrow_mut() = c.note;
        }
        self.reload();
    }

    /// Show a new list. Replacing the quick look keeps every tick and untick the user made
    /// (new items keep their default); otherwise ticks made meanwhile are added back.
    fn replace_list(&self, list: Checklist) {
        if self.ivars().carry_exact.get() {
            let old = self.ivars().list.replace(list);
            self.ivars().list.borrow_mut().carry_ticks(&old);
        } else {
            let ticked = self.ticked_paths();
            *self.ivars().list.borrow_mut() = list;
            self.keep_ticks(&ticked);
        }
    }

    /// Swap the quick look for the full results once the index is ready, but never under an
    /// open confirmation or a running scan or trash.
    fn swap_quick_look(&self) {
        let iv = self.ivars();
        let ready = !disk_tools::first_index_pending() || super::index_service::covers(&disk_tools::tools_home());
        if iv.quick.get() && !iv.busy.get() && !iv.alert_open.get() && ready {
            self.rescan();
        }
    }

    /// Run a confirmation; the quick look waits until it closes.
    fn run_alert(&self, alert: &objc2_app_kit::NSAlert) -> objc2_app_kit::NSModalResponse {
        self.ivars().alert_open.set(true);
        let r = alert.runModal();
        self.ivars().alert_open.set(false);
        r
    }

    fn ticked_paths(&self) -> std::collections::HashSet<PathBuf> {
        self.ivars().list.borrow().checked().iter().map(|i| i.path.clone()).collect()
    }

    /// Re-apply ticks the user made before the list was replaced (only adds ticks, so default
    /// ticks from a fresh result stay).
    fn keep_ticks(&self, ticked: &std::collections::HashSet<PathBuf>) {
        if ticked.is_empty() {
            return;
        }
        let mut l = self.ivars().list.borrow_mut();
        for g in &mut l.groups {
            for it in &mut g.items {
                if ticked.contains(&it.path) {
                    it.checked = true;
                }
            }
        }
    }

    /// Every half second while scanning: "Scanning… 1,234,567 items · 12 s".
    fn tick_progress(&self, generation: u64) {
        let iv = self.ivars();
        if iv.generation.get() != generation || !iv.busy.get() {
            return;
        }
        let secs = iv.scan_started.get().map_or(0, |t| t.elapsed().as_secs());
        let d = iv.dup_progress.borrow().clone();
        let total = d.files_total.load(Ordering::Relaxed);
        let scanned = iv.scanned.load(Ordering::Relaxed);
        let mut text = if total > 0 {
            format!(
                "Comparing files… {} of {}  ·  {secs} s",
                super::index_service::group(d.files_done.load(Ordering::Relaxed)),
                super::index_service::group(total)
            )
        } else if scanned > 0 {
            format!("Scanning… {} items  ·  {secs} s", super::index_service::group(scanned))
        } else {
            format!("Scanning…  ·  {secs} s")
        };
        let note = iv.note.borrow().clone();
        if !note.is_empty() && total > 0 {
            text = format!("{text}  ({note})");
        }
        let catching_up = super::index_service::catching_up();
        if catching_up {
            text = format!("Index catching up  ·  {text}");
        }
        self.set_status(&text);
        if let Some(l) = iv.status.get() {
            let tip = "Still catching up on changes made while Ferrite wasn't running, so the first scan after launch is slower.";
            l.setToolTip(catching_up.then(|| ns(tip)).as_deref());
        }
        let kind = iv.kind;
        let when = dispatch2::DispatchTime::NOW.time(500_000_000);
        let _ = dispatch2::DispatchQueue::main().after(when, move || {
            if let Some(w) = find(kind) {
                w.tick_progress(generation);
            }
        });
    }

    pub fn is_busy(&self) -> bool {
        self.ivars().busy.get()
    }

    pub fn row_count(&self) -> usize {
        self.ivars().list.borrow().len()
    }

    /// The list changed shape (new results, sorted, items removed): reload it, keeping the
    /// groups the user collapsed collapsed and the scroll position where it was.
    fn reload(&self) {
        self.update_primary_later();
        if let Some(ov) = self.ivars().outline.get() {
            let groups = self.ivars().list.borrow().groups.len();
            // SAFETY: the numbers are group items of the outline (same encoding as its data source).
            let collapsed: Vec<usize> = (0..groups)
                .filter(|&g| unsafe {
                    ov.rowForItem(Some(&obj(encode(g, None)))) >= 0
                        && !ov.isItemExpanded(Some(&obj(encode(g, None))))
                })
                .collect();
            let origin = self.ivars().scroll.get().map(|s| s.contentView().bounds().origin);
            ov.reloadData();
            // SAFETY: nil expands every top-level item; then the numbers are group items.
            unsafe {
                ov.expandItem_expandChildren(None, true);
                for g in collapsed {
                    ov.collapseItem(Some(&obj(encode(g, None))));
                }
            }
            if let (Some(sv), Some(o)) = (self.ivars().scroll.get(), origin) {
                let clip = sv.contentView();
                clip.scrollToPoint(clip.constrainBoundsRect(NSRect::new(o, clip.bounds().size)).origin);
                sv.reflectScrolledClipView(&clip);
            }
        }
        self.update_summary();
        self.update_secondary();
    }

    /// Only ticks changed: redraw the checkbox column in place. No reload, so expanded and
    /// collapsed groups and the scroll position stay exactly as they are.
    fn refresh_checks(&self) {
        self.update_primary_later();
        if let Some(ov) = self.ivars().outline.get() {
            let rows = ov.numberOfRows();
            let col = ov.columnWithIdentifier(&ns("check"));
            if rows > 0 && col >= 0 {
                let r = objc2_foundation::NSIndexSet::indexSetWithIndexesInRange(
                    objc2_foundation::NSRange::new(0, rows as usize),
                );
                let c = objc2_foundation::NSIndexSet::indexSetWithIndex(col as usize);
                ov.reloadDataForRowIndexes_columnIndexes(&r, &c);
            }
        }
        self.update_summary();
    }

    fn update_summary(&self) {
        if self.ivars().map_on.get() {
            return; // the map writes its own summary
        }
        let list = self.ivars().list.borrow();
        let n = list.len();
        let total = list.total_bytes();
        let sel = list.checked_bytes();
        let text = match self.ivars().kind {
            ToolKind::LargeFiles => format!("{n} item{} using {}", plural(n), bytes(total)),
            ToolKind::FreeUpSpace => format!("{} can be freed  ·  {} selected", bytes(total), bytes(sel)),
            ToolKind::Duplicates => {
                let extra: u64 = list
                    .groups
                    .iter()
                    .map(|g| g.items.iter().map(|i| i.bytes).sum::<u64>() - g.items.iter().map(|i| i.bytes).max().unwrap_or(0))
                    .sum();
                format!(
                    "{} duplicate set{}  ·  {} in extra copies  ·  {} selected",
                    list.groups.len(),
                    plural(list.groups.len()),
                    bytes(extra),
                    bytes(sel)
                )
            }
            ToolKind::TidyDownloads => format!("{n} file{} to sort  ·  {} ticked", plural(n), list.checked().len()),
        };
        let text = if n == 0 && !self.ivars().busy.get() {
            match self.ivars().kind {
                ToolKind::TidyDownloads => "Downloads is already tidy".to_string(),
                ToolKind::Duplicates => "No duplicates found".to_string(),
                _ => "Nothing found".to_string(),
            }
        } else {
            text
        };
        if let Some(l) = self.ivars().summary.get() {
            l.setStringValue(&ns(&text));
        }
    }

    // ----- outline data -----

    fn flat(&self) -> bool {
        let l = self.ivars().list.borrow();
        l.groups.len() == 1 && l.groups[0].title.is_empty()
    }

    fn children_count(&self, k: Option<u64>) -> NSInteger {
        let l = self.ivars().list.borrow();
        match k.map(decode) {
            None if self.flat() => l.groups[0].items.len() as NSInteger,
            None => l.groups.len() as NSInteger,
            Some((g, None)) => l.groups.get(g).map_or(0, |g| g.items.len() as NSInteger),
            Some(_) => 0,
        }
    }

    fn child_key(&self, index: usize, k: Option<u64>) -> u64 {
        match k.map(decode) {
            None if self.flat() => encode(0, Some(index)),
            None => encode(index, None),
            Some((g, _)) => encode(g, Some(index)),
        }
    }

    fn cell(&self, col: &NSTableColumn, k: u64) -> Option<Retained<NSView>> {
        let mtm = self.mtm();
        let id = col.identifier().to_string();
        let (g, i) = decode(k);
        let list = self.ivars().list.borrow();
        let group = list.groups.get(g)?;
        if id == "check" && group.view_only {
            return None; // sizes only: nothing to tick
        }
        if id == "check" {
            // SAFETY: self implements toolCheck: and owns the window.
            let b = unsafe {
                NSButton::checkboxWithTitle_target_action(&ns(""), Some(self), Some(sel!(toolCheck:)), mtm)
            };
            b.setTag(k as NSInteger);
            let state = match i {
                Some(i) => isize::from(group.items.get(i)?.checked),
                None => {
                    b.setAllowsMixedState(true);
                    match list.group_state(g) {
                        GroupState::On => 1,
                        GroupState::Off => 0,
                        GroupState::Mixed => -1,
                    }
                }
            };
            b.setState(state);
            return Some(b.into_super().into_super());
        }
        let text = match (id.as_str(), i) {
            ("name", None) => return Some(self.text_cell(&group.title, true, false)),
            ("size", None) => bytes(list.group_bytes(g)),
            ("modified", None) => String::new(),
            ("modified", Some(i)) => index::stamp_to_time(group.items.get(i)?.mtime)
                .map(super::cell_render::format_date)
                .unwrap_or_default(),
            ("detail", None) => group.note.clone(),
            ("name", Some(i)) => {
                let it = group.items.get(i)?;
                return Some(self.name_cell(it));
            }
            ("size", Some(i)) => bytes(group.items.get(i)?.bytes),
            ("detail", Some(i)) => group.items.get(i)?.detail.clone(),
            _ => String::new(),
        };
        let cell = self.text_cell(&text, false, id == "detail");
        if id == "detail"
            && let Some(i) = i
            && let Some(it) = group.items.get(i)
            && let Ok(c) = cell.clone().downcast::<objc2_app_kit::NSTableCellView>()
            // SAFETY: reading the cell's own outlet.
            && let Some(tf) = unsafe { c.textField() }
        {
            // The full path, whatever the column shows.
            tf.setToolTip(Some(&ns(&format!("{}\n{}", it.detail, it.path.display()))));
        }
        Some(cell)
    }

    /// A label that fills its column and truncates (in the middle for details).
    fn text_cell(&self, text: &str, bold: bool, detail: bool) -> Retained<NSView> {
        let mtm = self.mtm();
        let cell = objc2_app_kit::NSTableCellView::new(mtm);
        let t = self.label(text, NSRect::ZERO, if bold { 13.0 } else { 12.0 }, bold);
        if detail {
            t.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingMiddle);
            t.setToolTip(Some(&ns(text)));
            t.setTextColor(Some(&objc2_app_kit::NSColor::secondaryLabelColor()));
        }
        t.setTranslatesAutoresizingMaskIntoConstraints(false);
        t.setContentCompressionResistancePriority_forOrientation(
            250.0,
            objc2_app_kit::NSLayoutConstraintOrientation::Horizontal,
        );
        cell.addSubview(&t);
        cell.setClipsToBounds(true);
        // SAFETY: t is a subview of cell.
        unsafe { cell.setTextField(Some(&t)) };
        objc2_app_kit::NSLayoutConstraint::activateConstraints(&objc2_foundation::NSArray::from_retained_slice(&[
            t.leadingAnchor().constraintEqualToAnchor_constant(&cell.leadingAnchor(), 2.0),
            t.trailingAnchor().constraintEqualToAnchor_constant(&cell.trailingAnchor(), -2.0),
            t.centerYAnchor().constraintEqualToAnchor(&cell.centerYAnchor()),
        ]));
        cell.into_super()
    }

    /// Icon + name, laid out to the column's width (the name truncates in the middle).
    fn name_cell(&self, it: &Item) -> Retained<NSView> {
        let mtm = self.mtm();
        let cell = objc2_app_kit::NSTableCellView::new(mtm);
        cell.setClipsToBounds(true);
        let icon = objc2_app_kit::NSWorkspace::sharedWorkspace().iconForFile(&ns(&it.path.to_string_lossy()));
        icon.setSize(NSSize::new(16.0, 16.0));
        let iv = NSImageView::imageViewWithImage(&icon, mtm);
        let t = self.label(&it.name, NSRect::ZERO, 13.0, false);
        t.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingMiddle);
        t.setToolTip(Some(&ns(&it.path.to_string_lossy())));
        t.setContentCompressionResistancePriority_forOrientation(
            250.0,
            objc2_app_kit::NSLayoutConstraintOrientation::Horizontal,
        );
        for v in [iv.as_super().as_super(), t.as_super().as_super()] {
            v.setTranslatesAutoresizingMaskIntoConstraints(false);
            cell.addSubview(v);
        }
        // SAFETY: both are subviews of cell.
        unsafe {
            cell.setImageView(Some(&iv));
            cell.setTextField(Some(&t));
        }
        objc2_app_kit::NSLayoutConstraint::activateConstraints(&objc2_foundation::NSArray::from_retained_slice(&[
            iv.leadingAnchor().constraintEqualToAnchor_constant(&cell.leadingAnchor(), 2.0),
            iv.centerYAnchor().constraintEqualToAnchor(&cell.centerYAnchor()),
            iv.widthAnchor().constraintEqualToConstant(16.0),
            iv.heightAnchor().constraintEqualToConstant(16.0),
            t.leadingAnchor().constraintEqualToAnchor_constant(&iv.trailingAnchor(), 6.0),
            t.trailingAnchor().constraintEqualToAnchor_constant(&cell.trailingAnchor(), -2.0),
            t.centerYAnchor().constraintEqualToAnchor(&cell.centerYAnchor()),
        ]));
        cell.into_super()
    }

    /// Header click: sort every group's items by that column (groups keep their order).
    fn sort_items(&self, key: &str, ascending: bool) {
        {
            let mut l = self.ivars().list.borrow_mut();
            for g in &mut l.groups {
                g.items.sort_by(|a, b| {
                    let o = match key {
                        "size" => a.bytes.cmp(&b.bytes),
                        "modified" => a.mtime.cmp(&b.mtime),
                        _ => fs_core::finder_name_cmp(&a.name, &b.name),
                    };
                    if ascending { o } else { o.reverse() }
                });
            }
        }
        self.reload();
    }

    fn toggle_key(&self, k: u64) {
        let (g, i) = decode(k);
        if self.ivars().list.borrow().groups.get(g).is_some_and(|g| g.view_only) {
            self.set_status("These folders are listed for their size only; use Show in Ferrite to look inside.");
            return;
        }
        let ok = {
            let mut l = self.ivars().list.borrow_mut();
            match i {
                Some(i) => l.toggle(g, i),
                None => {
                    let on = l.group_state(g) != GroupState::On;
                    l.set_group(g, on);
                    true
                }
            }
        };
        if !ok {
            self.set_status("One copy of each duplicate is always kept.");
        }
        self.refresh_checks();
    }

    // ----- actions -----

    /// What the main button acts on: ticked items; if none, the rows selected in the list (or the
    /// file picked on the map, in map mode).
    pub fn chosen_items(&self) -> Vec<Item> {
        let list = self.ivars().list.borrow();
        let ticked: Vec<Item> = list.checked().into_iter().cloned().collect();
        if !ticked.is_empty() || self.ivars().kind == ToolKind::TidyDownloads {
            return ticked;
        }
        if self.ivars().map_on.get() {
            return self.ivars().map_chosen.borrow().iter().cloned().collect();
        }
        let Some(ov) = self.ivars().outline.get() else { return Vec::new() };
        let rows = ov.selectedRowIndexes();
        let mut out = Vec::new();
        let mut r = rows.firstIndex();
        while r != objc2_foundation::NSNotFound as usize {
            if let Some(k) = ov.itemAtRow(r as NSInteger).and_then(|o| key(&o))
                && let (g, Some(i)) = decode(k)
                && let Some(it) = list.groups.get(g).filter(|g| !g.view_only).and_then(|g| g.items.get(i))
            {
                out.push(it.clone()); // view-only rows (sizes only) are never acted on
            }
            r = rows.indexGreaterThanIndex(r);
        }
        out
    }

    /// Title the main button with what it will act on, and disable it when that's nothing.
    fn update_primary(&self) {
        let Some(b) = self.ivars().primary.get() else { return };
        let busy = self.ivars().busy.get();
        let n = self.chosen_items().len();
        let title = match (self.ivars().kind, n) {
            (ToolKind::TidyDownloads, 0) => "Tidy Downloads".to_string(),
            (ToolKind::TidyDownloads, n) => format!("Tidy {n} File{}", plural(n)),
            (_, 0) => "Move to Trash…".to_string(),
            (_, 1) => "Move 1 Item to Trash…".to_string(),
            (_, n) => format!(
                "Move {} Items to Trash…",
                super::index_service::group(n as u64)
            ),
        };
        b.setTitle(&ns(&title));
        b.setEnabled(n > 0 && !busy);
    }

    /// After a reload the outline settles its selection on the next turn of the run loop.
    fn update_primary_later(&self) {
        let weak = Weak::from_retained(&self.retain());
        let bound = dispatch2::MainThreadBound::new(weak, self.mtm());
        dispatch2::DispatchQueue::main().exec_async(move || {
            let mtm = MainThreadMarker::new().expect("main");
            if let Some(w) = bound.into_inner(mtm).load() {
                w.update_primary();
            }
        });
    }

    fn build_map(&self, content: &NSView, frame: NSRect) {
        let mtm = self.mtm();
        // SAFETY: self implements toolMode: and owns the window.
        let seg = unsafe {
            objc2_app_kit::NSSegmentedControl::segmentedControlWithLabels_trackingMode_target_action(
                &objc2_foundation::NSArray::from_retained_slice(&[ns("List"), ns("Map")]),
                objc2_app_kit::NSSegmentSwitchTracking::SelectOne,
                Some(self),
                Some(sel!(toolMode:)),
                mtm,
            )
        };
        seg.setSelectedSegment(0);
        seg.setFrame(NSRect::new(NSPoint::new(W - 150.0, H - 42.0), NSSize::new(130.0, 24.0)));
        seg.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinXMargin | NSAutoresizingMaskOptions::ViewMinYMargin);
        content.addSubview(&seg);
        let _ = self.ivars().map_seg.set(seg);

        let bx = NSView::initWithFrame(NSView::alloc(mtm), frame);
        bx.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
        bx.setHidden(true);
        let (w, h) = (frame.size.width, frame.size.height);
        // Breadcrumb row.
        let up = self.button("Up", sel!(toolMapUp:), NSRect::new(NSPoint::new(0.0, h - 26.0), NSSize::new(64.0, 24.0)));
        up.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinYMargin);
        bx.addSubview(&up);
        let crumb = self.label("", NSRect::new(NSPoint::new(72.0, h - 22.0), NSSize::new(w - 72.0, 18.0)), 12.0, false);
        crumb.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingHead);
        crumb.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewMinYMargin);
        bx.addSubview(&crumb);
        // The segment list on the right.
        let list_w = (w * 0.38).clamp(220.0, 320.0);
        let table = objc2_app_kit::NSTableView::new(mtm);
        table.setStyle(NSTableViewStyle::Inset);
        table.setRowHeight(22.0);
        table.setHeaderView(None);
        for (id, width) in [("name", list_w - 176.0), ("size", 70.0), ("share", 56.0)] {
            let col = NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), &ns(id));
            col.setWidth(width);
            col.setMinWidth(30.0);
            table.addTableColumn(&col);
        }
        table.setColumnAutoresizingStyle(objc2_app_kit::NSTableViewColumnAutoresizingStyle::FirstColumnOnlyAutoresizingStyle);
        let menu = objc2_app_kit::NSMenu::new(mtm);
        for (title, action) in [("Reveal in Ferrite", sel!(ringRowReveal:)), ("Move to Trash…", sel!(ringRowTrash:))] {
            // SAFETY: plain menu item; self implements the action.
            let mi = unsafe {
                objc2_app_kit::NSMenuItem::initWithTitle_action_keyEquivalent(
                    objc2_app_kit::NSMenuItem::alloc(mtm),
                    &ns(title),
                    Some(action),
                    &ns(""),
                )
            };
            // SAFETY: self owns the window the menu lives in.
            unsafe { mi.setTarget(Some(self)) };
            menu.addItem(&mi);
        }
        // SAFETY: self owns the window, so it outlives the table and its menu.
        unsafe {
            table.setMenu(Some(&menu));
            table.setDataSource(Some(ProtocolObject::from_ref(self)));
            table.setDelegate(Some(ProtocolObject::from_ref(self)));
            table.setTarget(Some(self));
            table.setAction(Some(sel!(ringRowClicked:)));
        }
        let ts = NSScrollView::initWithFrame(
            NSScrollView::alloc(mtm),
            NSRect::new(NSPoint::new(w - list_w, 0.0), NSSize::new(list_w, h - 34.0)),
        );
        ts.setDocumentView(Some(&table));
        ts.setHasVerticalScroller(true);
        ts.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinXMargin | NSAutoresizingMaskOptions::ViewHeightSizable);
        bx.addSubview(&ts);
        // The ring, with four stat cards under it.
        let area_w = w - list_w - 12.0;
        let card_h = 54.0;
        let ring = RingView::new(mtm, self);
        ring.setFrame(NSRect::new(NSPoint::new(0.0, card_h + 8.0), NSSize::new(area_w, h - 34.0 - card_h - 8.0)));
        ring.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
        bx.addSubview(&ring);
        let mut cards = Vec::new();
        let cw = (area_w - 24.0) / 4.0;
        for i in 0..4 {
            let card = objc2_app_kit::NSBox::initWithFrame(
                objc2_app_kit::NSBox::alloc(mtm),
                NSRect::new(NSPoint::new(i as f64 * (cw + 8.0), 0.0), NSSize::new(cw, card_h)),
            );
            card.setBoxType(objc2_app_kit::NSBoxType::Custom);
            card.setTitlePosition(objc2_app_kit::NSTitlePosition::NoTitle);
            card.setCornerRadius(10.0);
            card.setBorderWidth(0.0);
            card.setFillColor(&NSColor::quaternarySystemFillColor());
            card.setContentViewMargins(NSSize::new(0.0, 0.0));
            let resize = match i {
                0 => NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewMaxXMargin,
                1 | 2 => NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewMinXMargin | NSAutoresizingMaskOptions::ViewMaxXMargin,
                _ => NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewMinXMargin,
            };
            card.setAutoresizingMask(resize | NSAutoresizingMaskOptions::ViewMaxYMargin);
            let inner = card.contentView().unwrap_or_else(|| NSView::new(mtm));
            let t = self.label("", NSRect::new(NSPoint::new(10.0, 30.0), NSSize::new(cw - 20.0, 16.0)), 11.0, false);
            t.setTextColor(Some(&NSColor::secondaryLabelColor()));
            t.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
            let v = self.label("", NSRect::new(NSPoint::new(10.0, 8.0), NSSize::new(cw - 20.0, 20.0)), 15.0, true);
            v.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingMiddle);
            v.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
            inner.addSubview(&t);
            inner.addSubview(&v);
            bx.addSubview(&card);
            cards.push((t, v));
        }
        content.addSubview(&bx);
        let _ = self.ivars().map_box.set(bx);
        let _ = self.ivars().ring.set(ring);
        let _ = self.ivars().ring_list.set(table);
        let _ = self.ivars().cards.set(cards);
        let _ = self.ivars().crumb.set(crumb);
        let _ = self.ivars().map_up.set(up);
    }

    /// Switch Large Files between the list and the map. Leaving the map drops its data.
    pub fn set_map_mode(&self, on: bool) {
        let iv = self.ivars();
        let (Some(bx), Some(scroll), Some(ring)) = (iv.map_box.get(), iv.scroll.get(), iv.ring.get()) else {
            return;
        };
        iv.map_on.set(on);
        bx.setHidden(!on);
        scroll.setHidden(on);
        if let Some(seg) = iv.map_seg.get() {
            seg.setSelectedSegment(if on { 1 } else { 0 });
        }
        // Kind, age and size filter the list; the map shows everything in the folder.
        if let Some(p) = iv.kind_popup.get() {
            p.setEnabled(!on);
        }
        if let Some(p) = iv.age_popup.get() {
            p.setEnabled(!on);
        }
        if let Some(sl) = iv.slider.get() {
            sl.setEnabled(!on);
        }
        *iv.map_chosen.borrow_mut() = None;
        if on {
            *iv.map_root.borrow_mut() = None;
            *iv.map_top.borrow_mut() = None;
            self.compute_map();
        } else {
            iv.map_gen.set(iv.map_gen.get() + 1);
            iv.map_busy.set(false);
            ring.clear();
            iv.ring_kids.borrow_mut().clear();
            iv.ring_segs.borrow_mut().clear();
            if let Some(t) = iv.ring_list.get() {
                t.reloadData();
            }
        }
        self.update_primary();
    }

    /// Read the shown folder's children from the index (off the main thread) and draw the ring.
    fn compute_map(&self) {
        let iv = self.ivars();
        if iv.ring.get().is_none() {
            return;
        }
        let root = iv.map_root.borrow().clone();
        let scope = {
            let f = iv.filters.borrow();
            match f.scope {
                Scope::Mac => None,
                Scope::Home => Some(disk_tools::tools_home()),
                Scope::Folder => Some(iv.context.borrow().clone()),
            }
        };
        let generation = iv.map_gen.get() + 1;
        iv.map_gen.set(generation);
        iv.map_busy.set(true);
        let weak = Weak::from_retained(&self.retain());
        super::content::in_background(
            move || {
                super::index_service::with_indexes(|vols| {
                    use index::Columns;
                    let target = root.or(scope).or_else(|| {
                        let roots: Vec<PathBuf> = vols.iter().map(|v| v.base.root().to_path_buf()).collect();
                        roots.iter().find(|r| r.as_path() == std::path::Path::new("/")).or(roots.first()).cloned()
                    })?;
                    let vol = vols
                        .iter()
                        .filter(|v| target.starts_with(v.base.root()))
                        .max_by_key(|v| v.base.root().as_os_str().len())?;
                    let (mut kids, items) = disktools::ring_children(vol, &target);
                    // The index can lag a moment behind the disk (e.g. right after trashing).
                    kids.retain(|k| std::fs::symlink_metadata(&k.path).is_ok());
                    Some((target, kids, items))
                })
                .flatten()
                .map(|(target, kids, items)| {
                    let usage = volume_usage(&target);
                    (target, kids, items, usage)
                })
            },
            move |r: Option<MapResult>| {
                let Some(w) = weak.load() else { return };
                if w.ivars().map_gen.get() != generation {
                    return;
                }
                w.ivars().map_busy.set(false);
                let Some((root, kids, items, usage)) = r else {
                    w.set_status("This folder isn't in the index.");
                    return;
                };
                if w.ivars().map_top.borrow().is_none() {
                    *w.ivars().map_top.borrow_mut() = Some(root.clone());
                }
                *w.ivars().map_root.borrow_mut() = Some(root);
                w.ivars().usage.set(usage);
                w.show_ring(kids, items);
            },
        );
    }

    /// Lay out and show the ring for `kids`, with its center text and stat cards.
    fn show_ring(&self, kids: Vec<disktools::RingChild>, items: u64) {
        let iv = self.ivars();
        let root = iv.map_root.borrow().clone().unwrap_or_default();
        let sizes: Vec<u64> = kids.iter().map(|k| k.bytes).collect();
        let segs = disktools::ring_layout(&sizes, 1.6, 0.02);
        let folder_total: u64 = sizes.iter().sum();
        let usage = iv.usage.get();
        let pct = |part: u64, whole: u64| -> String {
            if whole == 0 {
                String::new()
            } else {
                let p = part as f64 * 100.0 / whole as f64;
                if p < 0.1 && part > 0 { "<0.1%".into() } else { format!("{p:.1}%") }
            }
        };
        // Colors follow the name (the same folder keeps its color), moved on to the next free
        // one when two segments of this ring would match.
        let mut used = [false; 10];
        let arcs: Vec<RingArc> = segs
            .iter()
            .map(|s| {
                let (name, color) = match s.child {
                    Some(i) => {
                        let mut c = super::ring_view::color_index(&kids[i].name) % 10;
                        if used.iter().any(|u| !u) {
                            while used[c] {
                                c = (c + 1) % 10;
                            }
                        }
                        used[c] = true;
                        (kids[i].name.clone(), c)
                    }
                    None => (format!("Other ({} items)", s.count), 0),
                };
                RingArc {
                    seg: s.clone(),
                    size: bytes(s.bytes),
                    share: format!("{} of this folder", pct(s.bytes, folder_total)),
                    name,
                    color,
                }
            })
            .collect();
        // At the top of a volume, the disk's own numbers, counted as System Settings does
        // (summed folder sizes can over-count APFS clones and hard links, and include purgeable
        // files); elsewhere, the folder's.
        let (big, caption) = match usage {
            Some((d, true)) => (bytes(d.used), format!("{} of the disk used", pct(d.used, d.total))),
            Some((d, false)) => (bytes(folder_total), format!("{} of the disk", pct(folder_total, d.total))),
            None => (bytes(folder_total), String::new()),
        };
        if let Some(r) = iv.ring.get() {
            r.set_ring(
                arcs,
                Center {
                    title: display_name(&root),
                    big,
                    caption,
                },
            );
        }
        let cards: [(String, String); 4] = match usage {
            Some((d, true)) => [
                ("Used".into(), bytes(d.used)),
                ("Available".into(), bytes(d.available)),
                ("Purgeable".into(), bytes(d.purgeable)),
                ("Total".into(), bytes(d.total)),
            ],
            _ => [
                ("Size".into(), bytes(folder_total)),
                ("Items".into(), super::index_service::group(items)),
                (
                    "Largest item".into(),
                    kids.first().map(|k| format!("{} · {}", k.name, bytes(k.bytes))).unwrap_or_else(|| "—".into()),
                ),
                (
                    "Share of disk".into(),
                    usage.map(|(d, _)| pct(folder_total, d.total)).filter(|p| !p.is_empty()).unwrap_or_else(|| "—".into()),
                ),
            ],
        };
        if let Some(cs) = iv.cards.get() {
            for ((t, v), (title, value)) in cs.iter().zip(cards.iter()) {
                t.setStringValue(&ns(title));
                v.setStringValue(&ns(value));
                v.setToolTip(Some(&ns(value)));
            }
        }
        if let Some(l) = iv.summary.get() {
            l.setStringValue(&ns(&format!("{} in {}", bytes(folder_total), display_name(&root))));
        }
        *iv.ring_kids.borrow_mut() = kids;
        *iv.ring_segs.borrow_mut() = segs;
        iv.other_open.set(false);
        if let Some(t) = iv.ring_list.get() {
            t.reloadData();
        }
        self.update_crumb();
    }

    fn update_crumb(&self) {
        let iv = self.ivars();
        let root = iv.map_root.borrow().clone().unwrap_or_default();
        let top = iv.map_top.borrow().clone().unwrap_or_default();
        let mut parts = vec![display_name(&top)];
        if let Ok(rel) = root.strip_prefix(&top) {
            parts.extend(rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()));
        }
        if let Some(c) = iv.crumb.get() {
            c.setStringValue(&ns(&parts.join(" › ")));
            c.setToolTip(Some(&ns(&root.to_string_lossy())));
        }
        if let Some(u) = iv.map_up.get() {
            u.setEnabled(root != top);
        }
    }

    /// A click on segment `i`: a folder opens, a file is picked (for the main button), and
    /// "Other" lists its items beside the ring.
    pub fn ring_clicked(&self, i: usize) {
        let seg = self.ivars().ring_segs.borrow().get(i).cloned();
        let Some(seg) = seg else { return };
        let Some(ci) = seg.child else {
            self.ivars().other_open.set(true);
            if let Some(t) = self.ivars().ring_list.get() {
                t.reloadData();
            }
            self.set_status(&format!("Other: {} smaller items, listed on the right.", seg.count));
            return;
        };
        let child = self.ivars().ring_kids.borrow().get(ci).cloned();
        if let Some(c) = child {
            self.pick_child(&c);
        }
    }

    fn pick_child(&self, c: &disktools::RingChild) {
        if c.folder {
            *self.ivars().map_chosen.borrow_mut() = None;
            *self.ivars().map_root.borrow_mut() = Some(c.path.clone());
            self.compute_map();
        } else {
            *self.ivars().map_chosen.borrow_mut() = Some(child_item(c));
            self.select_in_list(&c.path);
            self.set_status(&format!("{}  ·  {}", c.path.display(), bytes(c.bytes)));
        }
        self.update_primary();
    }

    /// The middle of the ring (or Up): one folder up.
    pub fn ring_center_clicked(&self) {
        self.map_go_up();
    }

    pub fn ring_hover(&self, i: Option<usize>) {
        let text = i.and_then(|i| {
            let segs = self.ivars().ring_segs.borrow();
            let kids = self.ivars().ring_kids.borrow();
            let s = segs.get(i)?;
            Some(match s.child {
                Some(ci) => format!("{}  ·  {}", kids.get(ci)?.path.display(), bytes(s.bytes)),
                None => format!("Other: {} items  ·  {}", s.count, bytes(s.bytes)),
            })
        });
        if let Some(t) = text {
            self.set_status(&t);
        }
    }

    pub fn ring_menu(&self, i: usize) -> Option<Retained<objc2_app_kit::NSMenu>> {
        let ci = self.ivars().ring_segs.borrow().get(i)?.child?;
        let c = self.ivars().ring_kids.borrow().get(ci)?.clone();
        let mtm = self.mtm();
        let menu = objc2_app_kit::NSMenu::new(mtm);
        for (title, action) in [
            ("Reveal in Ferrite", sel!(toolMapReveal:)),
            ("Move to Trash…", sel!(toolMapTrash:)),
        ] {
            // SAFETY: plain menu item construction; self implements the actions.
            let mi = unsafe {
                objc2_app_kit::NSMenuItem::initWithTitle_action_keyEquivalent(
                    objc2_app_kit::NSMenuItem::alloc(mtm),
                    &ns(title),
                    Some(action),
                    &ns(""),
                )
            };
            // SAFETY: self owns the window the menu is shown in.
            unsafe { mi.setTarget(Some(self)) };
            menu.addItem(&mi);
        }
        *self.ivars().ring_menu_child.borrow_mut() = Some(c);
        Some(menu)
    }

    fn map_go_up(&self) {
        let iv = self.ivars();
        if iv.other_open.get() {
            iv.other_open.set(false);
            if let Some(t) = iv.ring_list.get() {
                t.reloadData();
            }
            return;
        }
        let root = iv.map_root.borrow().clone();
        let top = iv.map_top.borrow().clone();
        if let (Some(r), Some(t)) = (root, top)
            && r != t
            && let Some(parent) = r.parent()
        {
            *iv.map_root.borrow_mut() = Some(parent.to_path_buf());
            self.compute_map();
        }
    }

    /// Trash one child through the same checks, confirmation and history as the list.
    fn trash_child(&self, c: &disktools::RingChild, confirmed: bool) {
        self.trash_items(vec![child_item(c)], confirmed);
    }

    /// After trashing: lay out again once the index has seen the change.
    fn map_forget(&self, gone: &[PathBuf]) {
        if !self.ivars().map_on.get() || gone.is_empty() {
            return;
        }
        let kids: Vec<disktools::RingChild> = self
            .ivars()
            .ring_kids
            .borrow()
            .iter()
            .filter(|k| !gone.iter().any(|g| k.path.starts_with(g)))
            .cloned()
            .collect();
        *self.ivars().map_chosen.borrow_mut() = None;
        self.show_ring(kids, 0);
        self.ivars().map_busy.set(true);
        let weak = Weak::from_retained(&self.retain());
        let bound = dispatch2::MainThreadBound::new(weak, self.mtm());
        let when = dispatch2::DispatchTime::NOW.time(1_500_000_000);
        let _ = dispatch2::DispatchQueue::main().after(when, move || {
            let mtm = MainThreadMarker::new().expect("main");
            if let Some(w) = bound.into_inner(mtm).load() {
                w.ivars().map_busy.set(false);
                if w.ivars().map_on.get() {
                    w.compute_map();
                }
            }
        });
    }

    /// What the segment list shows: the segments, or what's inside "Other".
    fn ring_rows_list(&self) -> Vec<(Option<usize>, u64, usize)> {
        let segs = self.ivars().ring_segs.borrow();
        let kids = self.ivars().ring_kids.borrow();
        if self.ivars().other_open.get()
            && let Some(o) = segs.iter().find(|s| s.child.is_none())
        {
            return o.members.iter().map(|&i| (Some(i), kids[i].bytes, 1)).collect();
        }
        segs.iter().map(|s| (s.child, s.bytes, s.count)).collect()
    }

    fn ring_row_cell(&self, col: &NSTableColumn, row: usize) -> Option<Retained<NSView>> {
        let rows = self.ring_rows_list();
        let (child, b, count) = *rows.get(row)?;
        let kids = self.ivars().ring_kids.borrow();
        let total: u64 = kids.iter().map(|k| k.bytes).sum();
        let name = match child {
            Some(i) => kids.get(i)?.name.clone(),
            None => format!("Other ({count} items)"),
        };
        match col.identifier().to_string().as_str() {
            "name" => {
                let cell = self.text_cell(&format!("●  {name}"), false, false);
                if let Ok(c) = cell.clone().downcast::<objc2_app_kit::NSTableCellView>()
                    // SAFETY: reading the cell's own outlet.
                    && let Some(tf) = unsafe { c.textField() }
                {
                    let color = self
                        .ivars()
                        .ring
                        .get()
                        .and_then(|r| r.arcs().iter().find(|a| a.seg.child == child && child.is_some()).map(super::ring_view::color_for))
                        .unwrap_or_else(NSColor::systemGrayColor);
                    let attr = objc2_foundation::NSMutableAttributedString::from_nsstring(&ns(&format!("●  {name}")));
                    // SAFETY: NSForegroundColorAttributeName takes an NSColor; the range is the dot.
                    unsafe {
                        attr.addAttribute_value_range(
                            objc2_app_kit::NSForegroundColorAttributeName,
                            &color,
                            objc2_foundation::NSRange::new(0, 1),
                        )
                    };
                    tf.setAttributedStringValue(&attr);
                    tf.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingMiddle);
                    tf.setToolTip(Some(&ns(&name)));
                }
                Some(cell)
            }
            "size" => Some(self.text_cell(&bytes(b), false, false)),
            _ => {
                let p = if total == 0 { 0.0 } else { b as f64 * 100.0 / total as f64 };
                Some(self.text_cell(&format!("{p:.0}%"), false, true))
            }
        }
    }

    /// A click on the segment list does what clicking that segment does.
    fn ring_row(&self, row: usize) {
        let rows = self.ring_rows_list();
        let Some(&(child, _, _)) = rows.get(row) else { return };
        match child {
            Some(ci) => {
                let c = self.ivars().ring_kids.borrow().get(ci).cloned();
                if let Some(c) = c {
                    self.pick_child(&c);
                }
            }
            None => {
                let i = self.ivars().ring_segs.borrow().iter().position(|s| s.child.is_none());
                if let Some(i) = i {
                    self.ring_clicked(i);
                }
            }
        }
    }

    fn clicked_row_child(&self) -> Option<disktools::RingChild> {
        let t = self.ivars().ring_list.get()?;
        let r = t.clickedRow();
        let rows = self.ring_rows_list();
        let ci = rows.get(usize::try_from(r).ok()?)?.0?;
        self.ivars().ring_kids.borrow().get(ci).cloned()
    }

    fn select_in_list(&self, path: &std::path::Path) {
        let Some(ov) = self.ivars().outline.get() else { return };
        let at = {
            let l = self.ivars().list.borrow();
            l.groups
                .iter()
                .enumerate()
                .find_map(|(g, grp)| grp.items.iter().position(|i| i.path == path).map(|i| (g, i)))
        };
        let Some((g, i)) = at else {
            // SAFETY: a nil sender is allowed.
            unsafe { ov.deselectAll(None) };
            return;
        };
        // SAFETY: the number is an item of the outline (same encoding as its data source).
        let row = unsafe { ov.rowForItem(Some(&obj(encode(g, Some(i))))) };
        if row >= 0 {
            ov.selectRowIndexes_byExtendingSelection(
                &objc2_foundation::NSIndexSet::indexSetWithIndex(row as usize),
                false,
            );
            ov.scrollRowToVisible(row);
        }
    }

    fn reveal_path(&self, p: PathBuf) {
        if let Some(parent) = p.parent() {
            let d = super::app_delegate::FerriteAppDelegate::shared(self.mtm());
            let w = d.new_window(Some(parent.to_path_buf()));
            w.select_after_load(p);
        }
    }

    fn reveal(&self) {
        let Some(ov) = self.ivars().outline.get() else { return };
        let row = if ov.clickedRow() >= 0 { ov.clickedRow() } else { ov.selectedRow() };
        if row < 0 {
            return;
        }
        let Some(k) = ov.itemAtRow(row).and_then(|o| key(&o)) else { return };
        let (g, Some(i)) = decode(k) else { return };
        let path = self.ivars().list.borrow().groups.get(g).and_then(|g| g.items.get(i)).map(|i| i.path.clone());
        if let Some(p) = path
            && let Some(parent) = p.parent()
        {
            let d = super::app_delegate::FerriteAppDelegate::shared(self.mtm());
            let w = d.new_window(Some(parent.to_path_buf()));
            w.select_after_load(p);
        }
    }

    /// The main button: Move to Trash (asks first) or Tidy Downloads.
    pub fn primary(&self, confirmed: bool) {
        if self.ivars().busy.get() {
            return;
        }
        if self.ivars().kind == ToolKind::TidyDownloads {
            self.tidy();
            return;
        }
        let items = self.chosen_items();
        if items.is_empty() {
            self.set_status("Tick or select something first.");
            return;
        }
        self.trash_items(items, confirmed);
    }

    /// Ask (unless `confirmed`), re-check, trash and record `items`. The list and the map both
    /// come through here.
    fn trash_items(&self, mut items: Vec<Item>, confirmed: bool) {
        if self.ivars().busy.get() {
            return;
        }
        // Backstop: nothing listed for its size only ever reaches the Trash, whatever the route.
        {
            let list = self.ivars().list.borrow();
            items.retain(|i| !list.is_view_only(&i.path));
        }
        if items.is_empty() {
            self.set_status("These folders are listed for their size only; use Show in Ferrite to look inside.");
            return;
        }
        let total: u64 = items.iter().map(|i| i.bytes).sum();
        if !confirmed {
            if background_mode() {
                self.set_status("Move to Trash needs confirmation.");
                return;
            }
            let alert = objc2_app_kit::NSAlert::new(self.mtm());
            alert.setMessageText(&ns(&format!(
                "Move {} item{} ({}) to the Trash?",
                items.len(),
                plural(items.len()),
                bytes(total)
            )));
            alert.setInformativeText(&ns("You can put them back with Put Back (⌘Z here), or from the Trash."));
            alert.addButtonWithTitle(&ns("Move to Trash"));
            alert.addButtonWithTitle(&ns("Cancel"));
            if self.run_alert(&alert) != objc2_app_kit::NSAlertFirstButtonReturn {
                self.swap_quick_look();
                return;
            }
        }
        let (items, mut skipped) = disktools::guard_copies(items, &self.ivars().sets.borrow());
        self.ivars().busy.set(true);
        self.set_status("Moving to the Trash…");
        let label = self.ivars().kind.title().to_string();
        let weak = Weak::from_retained(&self.retain());
        super::content::in_background(
            move || {
                let out = disktools::move_to_trash(&items, &*disk_tools::trasher());
                let mut h = CleanupHistory::load(&disk_tools::history_file());
                h.record(&label, out.trashed.clone());
                let _ = h.save(&disk_tools::history_file());
                out
            },
            move |out| {
                skipped.extend(out.skipped.iter().cloned());
                let Some(w) = weak.load() else { return };
                w.ivars().busy.set(false);
                let mut gone: Vec<PathBuf> = out.trashed.iter().map(|t| t.original.clone()).collect();
                gone.extend(out.skipped.iter().filter(|s| s.1.contains("no longer there")).map(|s| s.0.clone()));
                w.ivars().list.borrow_mut().remove_paths(&gone);
                w.reload();
                w.map_forget(&gone);
                let mut msg = format!(
                    "Moved {} item{} ({}) to the Trash.",
                    out.trashed.len(),
                    plural(out.trashed.len()),
                    bytes(out.bytes())
                );
                if !skipped.is_empty() {
                    msg.push_str(&format!(" Left {} alone: {}.", skipped.len(), skipped[0].1));
                    w.show_skips(skipped);
                }
                w.set_status(&msg);
                w.swap_quick_look();
            },
        );
    }

    /// Explain what wasn't moved: grouped, capped lines; Show in Ferrite; and Authenticate… for
    /// items that need an administrator password.
    fn show_skips(&self, skipped: Vec<(PathBuf, String)>) {
        let lines = disktools::summarize_skips(&skipped, &super::util::home(), 8);
        eprintln!("Ferrite: {} item(s) weren't moved: {}", skipped.len(), lines.join(" ; "));
        if background_mode() {
            return;
        }
        let admin: Vec<PathBuf> = skipped
            .iter()
            .filter(|s| s.1.contains("administrator"))
            .map(|s| s.0.clone())
            .collect();
        let alert = objc2_app_kit::NSAlert::new(self.mtm());
        alert.setMessageText(&ns(&format!(
            "{} item{} weren't moved to the Trash",
            skipped.len(),
            plural(skipped.len())
        )));
        alert.setInformativeText(&ns(&lines.join("\n")));
        alert.addButtonWithTitle(&ns("OK"));
        alert.addButtonWithTitle(&ns("Show in Ferrite"));
        if !admin.is_empty() {
            alert.addButtonWithTitle(&ns("Authenticate…"));
        }
        let r = self.run_alert(&alert);
        if r == objc2_app_kit::NSAlertSecondButtonReturn {
            self.reveal_path(skipped[0].0.clone());
        } else if r == objc2_app_kit::NSAlertThirdButtonReturn {
            let weak = Weak::from_retained(&self.retain());
            let label = self.ivars().kind.title().to_string();
            super::content::in_background(
                move || {
                    let moved = disk_tools::trash_as_admin(&admin);
                    let mut h = CleanupHistory::load(&disk_tools::history_file());
                    h.record(&label, moved.clone());
                    let _ = h.save(&disk_tools::history_file());
                    moved
                },
                move |moved| {
                    if let Some(w) = weak.load() {
                        let gone: Vec<PathBuf> = moved.iter().map(|t| t.original.clone()).collect();
                        w.ivars().list.borrow_mut().remove_paths(&gone);
                        w.reload();
                        w.set_status(&format!(
                            "Moved {} item{} with an administrator password.",
                            gone.len(),
                            plural(gone.len())
                        ));
                    }
                },
            );
        }
    }

    fn tidy(&self) {
        let checked: std::collections::HashSet<PathBuf> =
            self.ivars().list.borrow().checked().iter().map(|i| i.path.clone()).collect();
        let plan: Vec<TidyMove> = self
            .ivars()
            .plan
            .borrow()
            .iter()
            .filter(|m| checked.contains(&m.from))
            .cloned()
            .collect();
        if plan.is_empty() {
            self.set_status("Nothing is ticked.");
            return;
        }
        self.ivars().busy.set(true);
        let weak = Weak::from_retained(&self.retain());
        super::content::in_background(
            move || {
                let r = disktools::apply_tidy(&disk_tools::downloads_dir(), &plan, std::time::SystemTime::now());
                disk_tools::save_last_tidy(Some(&r));
                r
            },
            move |r: TidyResult| {
                let Some(w) = weak.load() else { return };
                w.ivars().busy.set(false);
                let mut msg = format!("Moved {} file{}.", r.moved.len(), plural(r.moved.len()));
                if let Some((p, why)) = r.skipped.first() {
                    msg.push_str(&format!(" Left {} alone ({}: {why}).", r.skipped.len(), display_name(p)));
                }
                *w.ivars().pending.borrow_mut() = Some(msg);
                w.rescan();
            },
        );
    }

    /// Put Back the last cleanup, or Undo Tidy.
    pub fn secondary(&self) {
        if self.ivars().busy.get() {
            return;
        }
        self.ivars().busy.set(true);
        let weak = Weak::from_retained(&self.retain());
        if self.ivars().kind == ToolKind::TidyDownloads {
            super::content::in_background(
                || {
                    let Some(r) = disk_tools::load_last_tidy() else {
                        return Err("There's no tidy to undo.".to_string());
                    };
                    let errors = disktools::undo_tidy(&r);
                    disk_tools::save_last_tidy(None);
                    Ok((r.moved.len(), errors))
                },
                move |res| {
                    let Some(w) = weak.load() else { return };
                    w.ivars().busy.set(false);
                    let msg = match res {
                        Ok((n, errors)) if errors.is_empty() => format!("Put {n} file{} back.", plural(n)),
                        Ok((n, errors)) => format!("Put {n} file{} back; {} couldn't be: {}", plural(n), errors.len(), errors[0]),
                        Err(e) => e,
                    };
                    *w.ivars().pending.borrow_mut() = Some(msg);
                    w.rescan();
                },
            );
            return;
        }
        super::content::in_background(
            || {
                let mut h = CleanupHistory::load(&disk_tools::history_file());
                let label = h.last_label().unwrap_or_default().to_string();
                let back = h.put_back_last();
                let _ = h.save(&disk_tools::history_file());
                (label, back)
            },
            move |(label, back)| {
                let Some(w) = weak.load() else { return };
                w.ivars().busy.set(false);
                let n = back.restored.len();
                let mut msg = if n == 0 && back.failed.is_empty() {
                    "Nothing to put back.".to_string()
                } else {
                    format!("Put back {n} item{} from “{label}”.", plural(n))
                };
                if let Some((p, why)) = back.failed.first() {
                    msg.push_str(&format!(" {} couldn't be ({}: {why}).", back.failed.len(), display_name(p)));
                }
                w.update_secondary();
                w.set_status(&msg);
                // The index sees the restored items a moment later.
                let weak2 = Weak::from_retained(&w);
                let when = dispatch2::DispatchTime::NOW.time(1_500_000_000);
                let mtm = w.mtm();
                let bound = dispatch2::MainThreadBound::new(weak2, mtm);
                let _ = dispatch2::DispatchQueue::main().after(when, move || {
                    let mtm = MainThreadMarker::new().expect("main");
                    if let Some(w) = bound.into_inner(mtm).load() {
                        let status = w.ivars().status.get().map(|s| s.stringValue().to_string()).unwrap_or_default();
                        *w.ivars().pending.borrow_mut() = Some(status);
                        w.rescan();
                    }
                });
            },
        );
    }

    pub fn empty_trash(&self, confirmed: bool) {
        let weak = Weak::from_retained(&self.retain());
        disk_tools::empty_trash_flow(confirmed, move |msg| {
            if let Some(w) = weak.load()
                && !msg.is_empty()
            {
                w.set_status(&msg);
                w.update_secondary();
            }
        });
    }

    // ----- test driver -----

    /// Render the window's contents to a PNG (offscreen: no screen capture, no focus).
    pub fn test_snapshot(&self, path: &std::path::Path) -> bool {
        let Some(view) = self.window().contentView() else { return false };
        let rect = view.bounds();
        let Some(rep) = view.bitmapImageRepForCachingDisplayInRect(rect) else { return false };
        view.cacheDisplayInRect_toBitmapImageRep(rect, &rep);
        // SAFETY: an empty properties dictionary is valid for PNG.
        let data = unsafe {
            rep.representationUsingType_properties(
                objc2_app_kit::NSBitmapImageFileType::PNG,
                &objc2_foundation::NSDictionary::new(),
            )
        };
        data.is_some_and(|d| std::fs::write(path, d.to_vec()).is_ok())
    }

    pub fn test_dump(&self) -> String {
        let list = self.ivars().list.borrow();
        let groups: Vec<String> = list
            .groups
            .iter()
            .enumerate()
            .map(|(gi, g)| {
                let items: Vec<String> = g
                    .items
                    .iter()
                    .map(|i| format!("[{}] {} ({})", if i.checked { "x" } else { " " }, i.name, i.bytes))
                    .collect();
                format!("{} {{{:?}}}: {}", g.title, list.group_state(gi), items.join(", "))
            })
            .collect();
        let summary = self.ivars().summary.get().map(|l| l.stringValue().to_string()).unwrap_or_default();
        let status = self.ivars().status.get().map(|l| l.stringValue().to_string()).unwrap_or_default();
        let primary = self
            .ivars()
            .primary
            .get()
            .map(|b| format!("[{}{}]", b.title(), if b.isEnabled() { "" } else { " (off)" }))
            .unwrap_or_default();
        format!(
            "tool {} | {summary} | {status} | {primary} | {}",
            self.ivars().kind.title(),
            groups.join(" ; ")
        )
    }

    /// Squeeze the window to its minimum size and every column to `narrow` points, then report
    /// any cell whose view or text field reaches outside its column ("ok" when none do).
    pub fn test_cell_check(&self, narrow: f64) -> String {
        let win = self.window();
        let min = win.minSize();
        let f = win.frame();
        win.setFrame_display(NSRect::new(f.origin, min), true);
        let Some(ov) = self.ivars().outline.get() else { return "no outline".into() };
        for id in ["name", "size", "modified", "detail"] {
            if let Some(c) = ov.tableColumnWithIdentifier(&ns(id)) {
                c.setWidth(narrow);
            }
        }
        if let Some(v) = win.contentView() {
            v.layoutSubtreeIfNeeded();
        }
        ov.layoutSubtreeIfNeeded();
        let mut bad = Vec::new();
        let cols = ov.numberOfColumns();
        let mut checked = 0;
        for r in 0..ov.numberOfRows().min(300) {
            for c in 0..cols {
                let col = ov.rectOfColumn(c);
                let Some(v) = ov.viewAtColumn_row_makeIfNecessary(c, r, true) else { continue };
                v.layoutSubtreeIfNeeded();
                let mut views = vec![v.clone()];
                views.extend(v.subviews().iter());
                for x in views {
                    if x.downcast_ref::<NSTextField>().is_none() && !std::ptr::eq(&*x, &*v) {
                        continue;
                    }
                    let fr = x.convertRect_toView(x.bounds(), Some(ov));
                    checked += 1;
                    if fr.origin.x < col.origin.x - 0.5
                        || fr.origin.x + fr.size.width > col.origin.x + col.size.width + 0.5
                    {
                        let text = x
                            .downcast_ref::<NSTextField>()
                            .map(|t| t.stringValue().to_string())
                            .unwrap_or_else(|| "(cell view)".into());
                        bad.push(format!(
                            "row {r} col {c}: x {:.0}..{:.0} outside {:.0}..{:.0} [{}]",
                            fr.origin.x,
                            fr.origin.x + fr.size.width,
                            col.origin.x,
                            col.origin.x + col.size.width,
                            text.chars().take(30).collect::<String>()
                        ));
                    }
                }
            }
        }
        // In map mode: the segment list's cells and the stat cards' labels.
        if self.ivars().map_on.get()
            && let Some(t) = self.ivars().ring_list.get()
        {
            t.layoutSubtreeIfNeeded();
            for r in 0..t.numberOfRows().min(100) {
                for c in 0..t.numberOfColumns() {
                    let col = t.rectOfColumn(c);
                    let Some(v) = t.viewAtColumn_row_makeIfNecessary(c, r, true) else { continue };
                    v.layoutSubtreeIfNeeded();
                    for x in v.subviews().iter().filter(|x| x.downcast_ref::<NSTextField>().is_some()) {
                        let fr = x.convertRect_toView(x.bounds(), Some(t));
                        checked += 1;
                        if fr.origin.x < col.origin.x - 0.5 || fr.origin.x + fr.size.width > col.origin.x + col.size.width + 0.5 {
                            bad.push(format!("ring list row {r} col {c} overflows"));
                        }
                    }
                }
            }
        }
        if self.ivars().map_on.get()
            && let Some(cards) = self.ivars().cards.get()
        {
            for (t, v) in cards {
                for l in [t, v] {
                    // SAFETY: reading the label's own superview.
                    if let Some(card) = unsafe { l.superview() } {
                        let fr = l.frame();
                        checked += 1;
                        if fr.origin.x < -0.5 || fr.origin.x + fr.size.width > card.bounds().size.width + 0.5 {
                            bad.push(format!("card label “{}” overflows", l.stringValue()));
                        }
                    }
                }
            }
        }
        // Controls outside the table stay inside the window and don't overlap each other.
        let width = win.contentView().map_or(0.0, |v| v.bounds().size.width);
        if let Some(content) = win.contentView() {
            let subs: Vec<Retained<NSView>> = content
                .subviews()
                .iter()
                .filter(|v| v.downcast_ref::<NSScrollView>().is_none())
                .collect();
            let name = |v: &NSView| {
                v.downcast_ref::<NSTextField>()
                    .map(|t| t.stringValue().to_string())
                    .or_else(|| v.downcast_ref::<NSButton>().map(|b| b.title().to_string()))
                    .unwrap_or_else(|| "control".into())
            };
            for (i, a) in subs.iter().enumerate() {
                let fa = a.frame();
                if fa.origin.x < -0.5 || fa.origin.x + fa.size.width > width + 0.5 {
                    bad.push(format!("“{}” runs past the window", name(a)));
                }
                for b in &subs[i + 1..] {
                    let fb = b.frame();
                    let w = (fa.origin.x + fa.size.width).min(fb.origin.x + fb.size.width)
                        - fa.origin.x.max(fb.origin.x);
                    let h = (fa.origin.y + fa.size.height).min(fb.origin.y + fb.size.height)
                        - fa.origin.y.max(fb.origin.y);
                    if w > 0.5 && h > 0.5 {
                        bad.push(format!("“{}” overlaps “{}”", name(a), name(b)));
                    }
                }
            }
        }
        for l in [self.ivars().summary.get(), self.ivars().status.get(), self.ivars().slider_label.get()]
            .into_iter()
            .flatten()
        {
            let fr = l.frame();
            if fr.origin.x + fr.size.width > width + 0.5 {
                bad.push(format!("label “{}” runs past the window", l.stringValue()));
            }
        }
        if bad.is_empty() {
            format!("ok ({checked} views checked)")
        } else {
            format!("{} problem(s): {}", bad.len(), bad.join(" ; "))
        }
    }

    /// Select the list row named `name` (as a click would).
    pub fn test_select(&self, name: &str) {
        let path = {
            let l = self.ivars().list.borrow();
            l.groups.iter().flat_map(|g| g.items.iter()).find(|i| i.name == name).map(|i| i.path.clone())
        };
        // An unknown name ("none") clears the selection.
        self.select_in_list(&path.unwrap_or_default());
        self.update_primary();
    }

    /// ⌘A in the list (the outline's Select All).
    pub fn test_select_all(&self) {
        if let Some(ov) = self.ivars().outline.get() {
            // SAFETY: a nil sender is allowed.
            unsafe { ov.selectAll(None) };
        }
        self.update_primary();
    }

    /// The ring: center text and segments with size and angles ("ring off" if not shown).
    pub fn test_ring_dump(&self) -> String {
        let iv = self.ivars();
        let Some(r) = iv.ring.get().filter(|_| iv.map_on.get()) else {
            return "ring off".into();
        };
        let c = r.center_text();
        let segs: Vec<String> = r
            .arcs()
            .iter()
            .take(12)
            .map(|a| format!("{} {} {:.1}-{:.1}", a.name, a.seg.bytes, a.seg.start, a.seg.end))
            .collect();
        let crumb = iv.crumb.get().map(|c| c.stringValue().to_string()).unwrap_or_default();
        let cards: Vec<String> = iv
            .cards
            .get()
            .map(|cs| cs.iter().map(|(t, v)| format!("{}: {}", t.stringValue(), v.stringValue())).collect())
            .unwrap_or_default();
        format!(
            "ring {crumb} | {} / {} / {} | {} | {}",
            c.title,
            c.big,
            c.caption,
            cards.join(", "),
            segs.join(" ; ")
        )
    }

    /// Click the segment named `name` ("Other", or "center" for the middle).
    pub fn test_ring_click(&self, name: &str) {
        if name == "center" {
            self.ring_center_clicked();
            return;
        }
        let i = self.ivars().ring.get().and_then(|r| {
            r.arcs()
                .iter()
                .position(|a| a.name == name || (name == "Other" && a.seg.child.is_none()))
        });
        if let Some(i) = i {
            self.ring_clicked(i);
        }
    }

    /// Trash the child named `name` from the map, as if its confirmation was accepted.
    pub fn test_ring_trash(&self, name: &str) {
        let c = self.ivars().ring_kids.borrow().iter().find(|k| k.name == name).cloned();
        if let Some(c) = c {
            self.trash_child(&c, true);
        }
    }

    fn test_key(&self, what: &str) -> Option<u64> {
        if let Some(g) = what.strip_prefix("group:").and_then(|g| g.parse::<usize>().ok()) {
            return Some(encode(g, None));
        }
        let l = self.ivars().list.borrow();
        l.groups.iter().enumerate().find_map(|(g, grp)| {
            grp.items.iter().position(|i| i.name == what).map(|i| encode(g, Some(i)))
        })
    }

    /// Click the checkbox drawn in the row of `group:<i>` or an item name, the way a mouse
    /// click does (the row must be on screen in the scrolled list).
    pub fn test_click_check(&self, what: &str) -> bool {
        let Some(ov) = self.ivars().outline.get() else { return false };
        let Some(k) = self.test_key(what) else { return false };
        // SAFETY: the number is an item of the outline (same encoding as its data source).
        let row = unsafe { ov.rowForItem(Some(&obj(k))) };
        if row < 0 {
            return false;
        }
        let Some(v) = ov.viewAtColumn_row_makeIfNecessary(0, row, true) else { return false };
        let Ok(b) = v.downcast::<NSButton>() else { return false };
        // SAFETY: a nil sender is allowed.
        unsafe { b.performClick(None) };
        true
    }

    /// `<group> on|off`: expand or collapse a group, as its disclosure triangle does.
    pub fn test_expand(&self, g: usize, on: bool) {
        let Some(ov) = self.ivars().outline.get() else { return };
        let item = obj(encode(g, None));
        // SAFETY: the number is a group item of the outline.
        unsafe {
            if on {
                ov.expandItem(Some(&item));
            } else {
                ov.collapseItem(Some(&item));
            }
        }
    }

    /// Scroll the list so that `y` points are above the visible part.
    pub fn test_scroll(&self, y: f64) {
        let Some(sv) = self.ivars().scroll.get() else { return };
        let clip = sv.contentView();
        clip.scrollToPoint(NSPoint::new(0.0, y));
        sv.reflectScrolledClipView(&clip);
    }

    /// Which groups are expanded, and the list's scroll offset.
    pub fn test_outline_state(&self) -> String {
        let Some(ov) = self.ivars().outline.get() else { return String::new() };
        let n = self.ivars().list.borrow().groups.len();
        let open: Vec<String> = (0..n)
            // SAFETY: the number is a group item of the outline.
            .filter(|&g| unsafe { ov.isItemExpanded(Some(&obj(encode(g, None)))) })
            .map(|g| g.to_string())
            .collect();
        let y = self.ivars().scroll.get().map_or(0.0, |s| s.contentView().bounds().origin.y);
        format!("outline expanded=[{}] scroll={y:.0} rows={}", open.join(","), ov.numberOfRows())
    }

    /// `all`, `none`, `group:<i>` or an item name (toggled, as a click would).
    pub fn test_check(&self, what: &str) {
        if what == "all" || what == "none" {
            self.ivars().list.borrow_mut().set_all(what == "all");
            self.refresh_checks();
            return;
        }
        if let Some(g) = what.strip_prefix("group:").and_then(|g| g.parse::<usize>().ok()) {
            self.toggle_key(encode(g, None));
            return;
        }
        let at = {
            let l = self.ivars().list.borrow();
            l.groups.iter().enumerate().find_map(|(g, grp)| {
                grp.items.iter().position(|i| i.name == what).map(|i| (g, i))
            })
        };
        if let Some((g, i)) = at {
            self.toggle_key(encode(g, Some(i)));
        }
    }

    /// `minsize <bytes>`, `kind <label>`, `age <days|any>`, `scope mac|home|folder`.
    pub fn test_set(&self, key: &str, value: &str) {
        {
            let mut f = self.ivars().filters.borrow_mut();
            match key {
                "minsize" => f.min_bytes = value.parse().unwrap_or(f.min_bytes),
                "kind" => {
                    f.kind = KindFilter::ALL
                        .into_iter()
                        .find(|k| k.label().to_lowercase().starts_with(&value.to_lowercase()))
                        .unwrap_or(KindFilter::Any)
                }
                "age" => f.age_days = value.parse().ok(),
                "scope" => {
                    f.scope = match value {
                        "home" => Scope::Home,
                        "folder" => Scope::Folder,
                        _ => Scope::Mac,
                    }
                }
                _ => {}
            }
        }
        // Show the same settings in the filter row.
        let f = self.ivars().filters.borrow().clone();
        if let Some(p) = self.ivars().scope_popup.get() {
            let dup = self.ivars().kind == ToolKind::Duplicates;
            p.selectItemAtIndex(match (f.scope, dup) {
                (Scope::Folder, _) => 2,
                (Scope::Home, false) | (Scope::Mac, true) => 1,
                _ => 0,
            });
        }
        if let Some(p) = self.ivars().kind_popup.get() {
            p.selectItemAtIndex(KindFilter::ALL.iter().position(|k| *k == f.kind).unwrap_or(0) as NSInteger);
        }
        if let Some(p) = self.ivars().age_popup.get() {
            p.selectItemAtIndex(AGES.iter().position(|a| a.0 == f.age_days).unwrap_or(0) as NSInteger);
        }
        if let Some(sl) = self.ivars().slider.get()
            && let Some(i) = self.stops().iter().position(|x| *x == f.min_bytes)
        {
            sl.setDoubleValue(i as f64);
        }
        self.update_slider_label();
        self.rescan();
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// A map child as a checklist item (for the trash path and the main button).
fn child_item(c: &disktools::RingChild) -> Item {
    Item {
        path: c.path.clone(),
        name: c.name.clone(),
        kind: c.kind,
        flags: c.flags,
        bytes: c.bytes,
        size: c.size,
        mtime: c.mtime,
        checked: true,
        ..Default::default()
    }
}

/// A map computation's result: the folder, its children, its item count and its volume's space.
type MapResult = (PathBuf, Vec<disktools::RingChild>, u64, Option<(disktools::DiskSpace, bool)>);

/// The space on the volume holding `p` as System Settings counts it, and whether `p` is the top
/// of that volume. Asks Foundation for the important-usage figure (tens of ms at times), so call
/// it off the main thread. Raw statfs free space stays for "will this fit right now" checks.
fn volume_usage(p: &std::path::Path) -> Option<(disktools::DiskSpace, bool)> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
    // SAFETY: zeroed statfs is a valid out-parameter; c is a valid path.
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let bs = st.f_bsize as u64;
    let space = disktools::disk_space(st.f_blocks * bs, st.f_bavail * bs, super::pathbar::important_available(p));
    // SAFETY: f_mntonname is a NUL-terminated C string inside the struct.
    let mnt = unsafe { std::ffi::CStr::from_ptr(st.f_mntonname.as_ptr()) };
    let at_root = mnt.to_bytes() == p.as_os_str().as_bytes()
        || (p == std::path::Path::new("/") && mnt.to_bytes() == b"/System/Volumes/Data");
    Some((space, at_root))
}
