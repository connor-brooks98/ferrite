//! ⌥Space quick search: a floating panel with a search field and the top 10 results, reachable
//! from any app through a global hotkey (Carbon `RegisterEventHotKey`, which needs no
//! accessibility permission).

use super::app_delegate::FerriteAppDelegate;
use super::util::{background_mode, display_name, file_url, home, ns};
use index::OvEntry;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSControlTextEditingDelegate, NSEventModifierFlags, NSPanel,
    NSScreen, NSSearchField, NSSearchFieldDelegate, NSTableColumn, NSTableView,
    NSTableViewDataSource, NSTableViewDelegate, NSTextFieldDelegate, NSTextView, NSWindowDelegate,
    NSWindowStyleMask, NSWindowTitleVisibility,
};
use objc2_foundation::{
    MainThreadMarker, NSInteger, NSNotification, NSObjectProtocol, NSPoint, NSRect, NSSize,
};
use std::cell::{Cell, OnceCell, RefCell};
use std::ffi::c_void;
use std::path::PathBuf;

const ROWS: usize = 10;
const WIDTH: f64 = 640.0;
const FIELD_H: f64 = 44.0;
const ROW_H: f64 = 26.0;

// ---------- global hotkey (Carbon) ----------

#[repr(C)]
struct EventHotKeyID {
    signature: u32,
    id: u32,
}

#[repr(C)]
struct EventTypeSpec {
    event_class: u32,
    event_kind: u32,
}

type EventHandler = extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetApplicationEventTarget() -> *mut c_void;
    fn InstallEventHandler(
        target: *mut c_void,
        handler: EventHandler,
        num_types: u32,
        list: *const EventTypeSpec,
        user_data: *mut c_void,
        out_ref: *mut *mut c_void,
    ) -> i32;
    fn RegisterEventHotKey(
        key_code: u32,
        modifiers: u32,
        id: EventHotKeyID,
        target: *mut c_void,
        options: u32,
        out_ref: *mut *mut c_void,
    ) -> i32;
    fn UnregisterEventHotKey(hotkey: *mut c_void) -> i32;
}

/// The handler is installed once; the registered shortcut can change (Settings).
static HANDLER_INSTALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static HOTKEY_REF: std::sync::atomic::AtomicPtr<c_void> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

const K_EVENT_CLASS_KEYBOARD: u32 = u32::from_be_bytes(*b"keyb");
const K_EVENT_HOT_KEY_PRESSED: u32 = 5;

extern "C" fn hotkey_pressed(_call: *mut c_void, _event: *mut c_void, _data: *mut c_void) -> i32 {
    // Carbon delivers application-target events on the main thread.
    if let Some(mtm) = MainThreadMarker::new() {
        toggle(mtm);
    }
    0
}

/// Register the global shortcut in place of the current one. Errors are Carbon `OSStatus`
/// codes (the old shortcut is gone either way).
pub fn register(keycode: u32, mods: u32) -> Result<(), i32> {
    use std::sync::atomic::Ordering;
    let spec = EventTypeSpec {
        event_class: K_EVENT_CLASS_KEYBOARD,
        event_kind: K_EVENT_HOT_KEY_PRESSED,
    };
    let mut handler_ref = std::ptr::null_mut();
    let mut hotkey_ref = std::ptr::null_mut();
    unregister();
    // SAFETY: plain Carbon calls with valid pointers; the handler is a static function.
    unsafe {
        let target = GetApplicationEventTarget();
        if !HANDLER_INSTALLED.load(Ordering::Relaxed) {
            let st = InstallEventHandler(
                target,
                hotkey_pressed,
                1,
                &spec,
                std::ptr::null_mut(),
                &mut handler_ref,
            );
            if st != 0 {
                return Err(st);
            }
            HANDLER_INSTALLED.store(true, Ordering::Relaxed);
        }
        let id = EventHotKeyID {
            signature: u32::from_be_bytes(*b"FRRT"),
            id: 1,
        };
        let st = RegisterEventHotKey(keycode, mods, id, target, 0, &mut hotkey_ref);
        if st != 0 {
            return Err(st);
        }
    }
    HOTKEY_REF.store(hotkey_ref, Ordering::Relaxed);
    Ok(())
}

/// Remove the global shortcut (if one is registered).
pub fn unregister() {
    let old = HOTKEY_REF.swap(std::ptr::null_mut(), std::sync::atomic::Ordering::Relaxed);
    if !old.is_null() {
        // SAFETY: old came from RegisterEventHotKey and is unregistered only once.
        unsafe { UnregisterEventHotKey(old) };
    }
}

/// Use `h` as the quick-search shortcut (Settings). Background checks never touch the real
/// global shortcut. Err: the reason to show.
pub fn apply_hotkey(h: crate::model::Hotkey) -> Result<(), String> {
    if background_mode() {
        return Ok(());
    }
    match h.combo {
        None => {
            unregister();
            Ok(())
        }
        Some((key, mods)) => register(key, mods).map_err(|st| {
            eprintln!("Ferrite: couldn't register {} (OSStatus {st})", h.title);
            format!("{} is used by another app. Pick another shortcut.", h.title)
        }),
    }
}

/// At launch: the saved shortcut (⌥Space by default), or a one-time notice if another app owns it. Skipped in background checks.
pub fn install(mtm: MainThreadMarker) {
    if background_mode() {
        return;
    }
    let h = super::prefs::load_hotkey();
    if apply_hotkey(h).is_err() {
        let defaults = super::util::defaults();
        if !defaults.boolForKey(&ns("hotkeyNoticeShown")) {
            defaults.setBool_forKey(true, &ns("hotkeyNoticeShown"));
            let alert = objc2_app_kit::NSAlert::new(mtm);
            alert.setMessageText(&ns(&format!("{} is used by another app", h.title)));
            alert.setInformativeText(&ns(
                "Ferrite's quick search shortcut couldn't be set. Pick another one in Settings › Search.",
            ));
            alert.runModal();
        }
    }
}

// ---------- the panel ----------

pub struct QuickIvars {
    panel: OnceCell<Retained<NSPanel>>,
    field: OnceCell<Retained<NSSearchField>>,
    table: OnceCell<Retained<NSTableView>>,
    rows: RefCell<Vec<OvEntry>>,
    generation: Cell<u64>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "FerriteQuickPanel"]
    #[ivars = QuickIvars]
    pub struct QuickPanel;

    unsafe impl NSObjectProtocol for QuickPanel {}

    unsafe impl NSWindowDelegate for QuickPanel {
        #[unsafe(method(windowDidResignKey:))]
        fn did_resign_key(&self, _n: &NSNotification) {
            self.close(); // clicking outside closes it
        }
    }

    unsafe impl NSControlTextEditingDelegate for QuickPanel {
        #[unsafe(method(control:textView:doCommandBySelector:))]
        fn do_command(&self, _c: &AnyObject, _tv: &NSTextView, cmd: Sel) -> bool {
            self.handle_command(cmd)
        }
    }

    unsafe impl NSTableViewDataSource for QuickPanel {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn number_of_rows(&self, _tv: &NSTableView) -> NSInteger {
            self.ivars().rows.borrow().len() as NSInteger
        }

        #[unsafe(method_id(tableView:objectValueForTableColumn:row:))]
        fn object_value(
            &self,
            _tv: &NSTableView,
            _col: Option<&NSTableColumn>,
            row: NSInteger,
        ) -> Option<Retained<AnyObject>> {
            self.row_text(row)
        }
    }

    unsafe impl NSTableViewDelegate for QuickPanel {}

    unsafe impl NSTextFieldDelegate for QuickPanel {}

    unsafe impl NSSearchFieldDelegate for QuickPanel {}

    impl QuickPanel {
        #[unsafe(method(quickChanged:))]
        fn quick_changed(&self, sender: &NSSearchField) {
            self.run(sender.stringValue().to_string());
        }

        #[unsafe(method(quickDoubleClick:))]
        fn quick_double_click(&self, _s: Option<&AnyObject>) {
            self.open_selected(false);
        }
    }
);

thread_local! {
    static PANEL: OnceCell<Retained<QuickPanel>> = const { OnceCell::new() };
}

fn shared(mtm: MainThreadMarker) -> Retained<QuickPanel> {
    PANEL.with(|p| p.get_or_init(|| QuickPanel::new(mtm)).clone())
}

/// ⌥Space: show the panel, or hide it if it's already up.
pub fn toggle(mtm: MainThreadMarker) {
    let p = shared(mtm);
    if p.panel().isVisible() {
        p.close();
    } else {
        p.show();
    }
}

impl QuickPanel {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(QuickIvars {
            panel: OnceCell::new(),
            field: OnceCell::new(),
            table: OnceCell::new(),
            rows: RefCell::new(Vec::new()),
            generation: Cell::new(0),
        });
        // SAFETY: NSObject's init.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.build(mtm);
        this
    }

    fn build(&self, mtm: MainThreadMarker) {
        let height = FIELD_H + ROW_H * ROWS as f64 + 8.0;
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::FullSizeContentView
            | NSWindowStyleMask::NonactivatingPanel;
        let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
            NSPanel::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(WIDTH, height)),
            style,
            NSBackingStoreType::Buffered,
            false,
        );
        // SAFETY: we own the panel for the whole app.
        unsafe { panel.setReleasedWhenClosed(false) };
        panel.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        panel.setTitlebarAppearsTransparent(true);
        panel.setMovableByWindowBackground(true);
        panel.setFloatingPanel(true);
        panel.setHidesOnDeactivate(false);
        for b in [
            objc2_app_kit::NSWindowButton::CloseButton,
            objc2_app_kit::NSWindowButton::MiniaturizeButton,
            objc2_app_kit::NSWindowButton::ZoomButton,
        ] {
            if let Some(btn) = panel.standardWindowButton(b) {
                btn.setHidden(true);
            }
        }
        panel.setDelegate(Some(ProtocolObject::from_ref(self)));

        let content = panel.contentView().expect("content view");
        let field = NSSearchField::initWithFrame(
            NSSearchField::alloc(mtm),
            NSRect::new(
                NSPoint::new(12.0, height - FIELD_H + 6.0),
                NSSize::new(WIDTH - 24.0, 30.0),
            ),
        );
        field.setPlaceholderString(Some(&ns("Search your Mac")));
        field.setFont(Some(&objc2_app_kit::NSFont::systemFontOfSize(17.0)));
        // SAFETY: self implements quickChanged: and outlives the field (both live for the app).
        unsafe {
            field.setTarget(Some(self));
            field.setAction(Some(sel!(quickChanged:)));
            field.setDelegate(Some(ProtocolObject::from_ref(self)));
        }
        field.setSendsSearchStringImmediately(true);
        content.addSubview(&field);

        let table = NSTableView::initWithFrame(
            NSTableView::alloc(mtm),
            NSRect::new(
                NSPoint::new(0.0, 0.0),
                NSSize::new(WIDTH, ROW_H * ROWS as f64),
            ),
        );
        let col = NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), &ns("main"));
        col.setWidth(WIDTH - 20.0);
        table.addTableColumn(&col);
        table.setHeaderView(None);
        table.setRowHeight(ROW_H - 2.0);
        // SAFETY: self outlives the table (both live for the whole app).
        unsafe {
            table.setDataSource(Some(ProtocolObject::from_ref(self)));
            table.setDelegate(Some(ProtocolObject::from_ref(self)));
            table.setTarget(Some(self));
            table.setDoubleAction(Some(sel!(quickDoubleClick:)));
        }
        let scroll = objc2_app_kit::NSScrollView::initWithFrame(
            objc2_app_kit::NSScrollView::alloc(mtm),
            NSRect::new(
                NSPoint::new(0.0, 4.0),
                NSSize::new(WIDTH, ROW_H * ROWS as f64),
            ),
        );
        scroll.setDocumentView(Some(&table));
        scroll.setDrawsBackground(false);
        content.addSubview(&scroll);

        let _ = self.ivars().panel.set(panel);
        let _ = self.ivars().field.set(field);
        let _ = self.ivars().table.set(table);
    }

    fn panel(&self) -> &NSPanel {
        self.ivars().panel.get().expect("built")
    }

    fn show(&self) {
        let panel = self.panel();
        if let Some(screen) = NSScreen::mainScreen(self.mtm()) {
            let f = screen.visibleFrame();
            let size = panel.frame().size;
            let x = f.origin.x + (f.size.width - size.width) / 2.0;
            let y = f.origin.y + f.size.height * 0.78 - size.height;
            panel.setFrameOrigin(NSPoint::new(x, y));
        }
        panel.makeKeyAndOrderFront(None);
        if let Some(field) = self.ivars().field.get() {
            panel.makeFirstResponder(Some(field));
            // SAFETY: selectText: is a standard NSTextField action.
            unsafe { field.selectText(None) };
        }
    }

    fn close(&self) {
        self.panel().orderOut(None);
    }

    fn row_text(&self, row: NSInteger) -> Option<Retained<AnyObject>> {
        let rows = self.ivars().rows.borrow();
        let e = rows.get(row as usize)?;
        let text = format!(
            "{}    —    {}",
            e.name,
            super::results::location_text(&e.path)
        );
        Some(ns(&text).into_super().into_super())
    }

    /// Run the query for `text` (This Mac scope); the newest keystroke wins.
    fn run(&self, text: String) {
        let generation = self.ivars().generation.get() + 1;
        self.ivars().generation.set(generation);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let tz = objc2_foundation::NSTimeZone::localTimeZone().secondsFromGMT() as i32;
        let mut q = query::parse(&text, now, tz, &home());
        q.excluded = super::prefs::load_search_exclusions();
        if q.is_empty() {
            self.set_rows(Vec::new());
            return;
        }
        let me = objc2::rc::Weak::from_retained(&self.retain());
        super::index_service::query(q, ROWS, move |r| {
            if let Some(p) = me.load()
                && p.ivars().generation.get() == generation
            {
                p.set_rows(r.rows);
            }
        });
    }

    fn set_rows(&self, rows: Vec<OvEntry>) {
        let any = !rows.is_empty();
        *self.ivars().rows.borrow_mut() = rows;
        if let Some(t) = self.ivars().table.get() {
            t.reloadData();
            if any {
                t.selectRowIndexes_byExtendingSelection(
                    &objc2_foundation::NSIndexSet::indexSetWithIndex(0),
                    false,
                );
            }
        }
    }

    fn handle_command(&self, cmd: Sel) -> bool {
        let Some(t) = self.ivars().table.get() else {
            return false;
        };
        let n = self.ivars().rows.borrow().len() as isize;
        let move_to = |r: isize| {
            if n > 0 {
                let r = r.clamp(0, n - 1);
                t.selectRowIndexes_byExtendingSelection(
                    &objc2_foundation::NSIndexSet::indexSetWithIndex(r as usize),
                    false,
                );
                t.scrollRowToVisible(r);
            }
        };
        if cmd == sel!(moveDown:) {
            move_to(t.selectedRow() + 1);
        } else if cmd == sel!(moveUp:) {
            move_to(t.selectedRow() - 1);
        } else if cmd == sel!(insertNewline:) {
            let cmd_down = NSApplication::sharedApplication(self.mtm())
                .currentEvent()
                .is_some_and(|e| e.modifierFlags().contains(NSEventModifierFlags::Command));
            self.open_selected(cmd_down);
        } else if cmd == sel!(cancelOperation:) {
            self.close();
        } else {
            return false;
        }
        true
    }

    fn selected(&self) -> Option<PathBuf> {
        let row = self.ivars().table.get()?.selectedRow();
        self.ivars()
            .rows
            .borrow()
            .get(row.max(0) as usize)
            .map(|e| e.path.clone())
    }

    /// Return opens the item (folders open in a Ferrite window); ⌘Return shows it in a Ferrite
    /// window.
    fn open_selected(&self, in_ferrite: bool) {
        let Some(p) = self.selected() else { return };
        self.close();
        if !super::results::missing(std::slice::from_ref(&p)).is_empty() {
            super::util::show_error(
                &format!("The item “{}” can’t be found.", display_name(&p)),
                "It may have been moved or deleted since the search ran.",
            );
            return;
        }
        let mtm = self.mtm();
        let is_folder = p.is_dir() && p.extension().is_none_or(|e| e != "app");
        if in_ferrite || is_folder {
            let (at, select) = if in_ferrite {
                (p.parent().map(PathBuf::from).unwrap_or_else(home), Some(p))
            } else {
                (p, None)
            };
            let w = FerriteAppDelegate::shared(mtm).new_window(Some(at));
            if let Some(s) = select {
                w.select_after_load(s);
            }
            if !background_mode() {
                NSApplication::sharedApplication(mtm).activate();
            }
        } else if let Some(t) = super::window::viewer_target(&p) {
            super::viewer_link::open_in_viewer(&t, fs_core::SortKey::Name, true);
        } else if background_mode() {
            super::testdriver::record_open(&p);
        } else {
            objc2_app_kit::NSWorkspace::sharedWorkspace().openURL(&file_url(&p));
        }
    }

    /// A disk was ejected: its rows can't be opened any more.
    pub fn drop_volume(mtm: MainThreadMarker, vol: &std::path::Path) {
        let p = shared(mtm);
        let rows: Vec<OvEntry> = p
            .ivars()
            .rows
            .borrow()
            .iter()
            .filter(|e| !e.path.starts_with(vol))
            .cloned()
            .collect();
        p.set_rows(rows);
    }

    // ----- background-check hooks (the panel is never put on screen in background mode) -----

    pub fn test_type(mtm: MainThreadMarker, text: &str) {
        let p = shared(mtm);
        if let Some(f) = p.ivars().field.get() {
            f.setStringValue(&ns(text));
        }
        p.run(text.to_string());
    }

    pub fn test_rows(mtm: MainThreadMarker) -> Vec<String> {
        shared(mtm)
            .ivars()
            .rows
            .borrow()
            .iter()
            .map(|e| e.name.clone())
            .collect()
    }
}
