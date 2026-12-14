//! Settings (⌘,): General (appearance, new windows, double-click, Full Disk Access), Sidebar
//! (which items show), Search (shortcut, the index, folders left out) and Updates.

use super::updater::{self, Status};
use super::util::{background_mode, ns};
use crate::model::{Appearance, Hotkey, InstallWay, NewWindowAt, SidebarShow, ViewMode};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSControlTextEditingDelegate, NSTableColumn, NSTableView, NSTableViewDataSource,
    NSTableViewDelegate,
};
use objc2_foundation::NSInteger;
use std::path::PathBuf;
use objc2_app_kit::{
    NSButton, NSColor, NSControlStateValueOff, NSControlStateValueOn, NSFont, NSImage,
    NSLayoutAttribute, NSPopUpButton, NSScrollView, NSStackView, NSTabViewController,
    NSTabViewControllerTabStyle, NSTabViewItem, NSTextField, NSTextView,
    NSUserInterfaceLayoutOrientation, NSView, NSViewController, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSEdgeInsets, NSNotificationCenter, NSObjectProtocol, NSPoint,
    NSRect, NSSize,
};
use std::cell::{OnceCell, RefCell};

const WIDTH: f64 = 520.0;

/// Tab order (Settings › Updates is opened directly by Check for Updates…).
const TAB_UPDATES: isize = 3;

/// The views folders can open in, in Finder's order.
const VIEWS: [(ViewMode, &str); 3] =
    [(ViewMode::Icon, "Icons"), (ViewMode::List, "List"), (ViewMode::Gallery, "Gallery")];

#[derive(Default)]
pub struct SettingsIvars {
    window: OnceCell<Retained<NSWindow>>,
    tabs: OnceCell<Retained<NSTabViewController>>,
    appearance: OnceCell<Retained<NSPopUpButton>>,
    double_click: OnceCell<Retained<NSButton>>,
    new_window_at: OnceCell<Retained<NSPopUpButton>>,
    default_view: OnceCell<Retained<NSPopUpButton>>,
    new_hidden: OnceCell<Retained<NSButton>>,
    new_preview: OnceCell<Retained<NSButton>>,
    sidebar_boxes: OnceCell<Vec<Retained<NSButton>>>,
    hotkey: OnceCell<Retained<NSPopUpButton>>,
    hotkey_error: OnceCell<Retained<NSTextField>>,
    index_usage: OnceCell<Retained<NSTextField>>,
    rebuild: OnceCell<Retained<NSButton>>,
    rebuild_note: OnceCell<Retained<NSTextField>>,
    exclusions: RefCell<Vec<PathBuf>>,
    exclusions_table: OnceCell<Retained<NSTableView>>,
    remove_exclusion: OnceCell<Retained<NSButton>>,
    fda_label: OnceCell<Retained<NSTextField>>,
    fda_button: OnceCell<Retained<NSButton>>,
    version: OnceCell<Retained<NSTextField>>,
    auto_check: OnceCell<Retained<NSButton>>,
    check_now: OnceCell<Retained<NSButton>>,
    status: OnceCell<Retained<NSTextField>>,
    notes_scroll: OnceCell<Retained<NSScrollView>>,
    notes: OnceCell<Retained<NSTextView>>,
    install: OnceCell<Retained<NSButton>>,
    way_note: OnceCell<Retained<NSTextField>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "FerriteSettingsController"]
    #[ivars = SettingsIvars]
    pub struct SettingsController;

    unsafe impl NSObjectProtocol for SettingsController {}

    unsafe impl NSTableViewDataSource for SettingsController {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn number_of_rows(&self, _tv: &NSTableView) -> NSInteger {
            self.ivars().exclusions.borrow().len() as NSInteger
        }

        #[unsafe(method_id(tableView:objectValueForTableColumn:row:))]
        fn object_value(
            &self,
            _tv: &NSTableView,
            _col: Option<&NSTableColumn>,
            row: NSInteger,
        ) -> Option<Retained<AnyObject>> {
            self.exclusion_text(row)
        }
    }

    unsafe impl NSControlTextEditingDelegate for SettingsController {}

    unsafe impl NSTableViewDelegate for SettingsController {
        #[unsafe(method(tableViewSelectionDidChange:))]
        fn selection_changed(&self, _n: &AnyObject) {
            self.refresh_exclusion_buttons();
        }
    }

    impl SettingsController {
        #[unsafe(method(appearanceChanged:))]
        fn appearance_changed(&self, _s: Option<&AnyObject>) {
            let i = self.ivars().appearance.get().map_or(0, |p| p.indexOfSelectedItem());
            let a = Appearance::ALL.get(i.max(0) as usize).copied().unwrap_or(Appearance::Auto);
            set_appearance(self.mtm(), a);
        }

        #[unsafe(method(doubleClickChanged:))]
        fn double_click_changed(&self, sender: &NSButton) {
            super::prefs::save_double_click_viewer(sender.state() == NSControlStateValueOn);
        }

        #[unsafe(method(newWindowAtChanged:))]
        fn new_window_at_changed(&self, sender: &NSPopUpButton) {
            let i = sender.indexOfSelectedItem().max(0) as usize;
            super::prefs::save_new_window_at(NewWindowAt::ALL.get(i).copied().unwrap_or(NewWindowAt::Home));
        }

        #[unsafe(method(defaultViewChanged:))]
        fn default_view_changed(&self, sender: &NSPopUpButton) {
            let i = sender.indexOfSelectedItem().max(0) as usize;
            super::prefs::save_default_view(VIEWS.get(i).map_or(ViewMode::List, |v| v.0));
        }

        #[unsafe(method(newHiddenChanged:))]
        fn new_hidden_changed(&self, sender: &NSButton) {
            super::prefs::save_hidden(sender.state() == NSControlStateValueOn);
        }

        #[unsafe(method(newPreviewChanged:))]
        fn new_preview_changed(&self, sender: &NSButton) {
            super::prefs::save_show_preview(sender.state() == NSControlStateValueOn);
        }

        #[unsafe(method(sidebarItemChanged:))]
        fn sidebar_item_changed(&self, sender: &NSButton) {
            let i = sender.tag().max(0) as usize;
            if let Some((key, _)) = SidebarShow::ITEMS.get(i) {
                set_sidebar_item(self.mtm(), key, sender.state() == NSControlStateValueOn);
            }
        }

        #[unsafe(method(hotkeyChanged:))]
        fn hotkey_changed(&self, sender: &NSPopUpButton) {
            let i = sender.indexOfSelectedItem().max(0) as usize;
            let h = Hotkey::ALL.get(i).copied().unwrap_or(Hotkey::ALL[0]);
            self.choose_hotkey(h);
        }

        #[unsafe(method(rebuildIndex:))]
        fn rebuild_index(&self, _s: Option<&AnyObject>) {
            self.start_rebuild();
        }

        #[unsafe(method(addExclusion:))]
        fn add_exclusion_action(&self, _s: Option<&AnyObject>) {
            if background_mode() {
                return;
            }
            let panel = objc2_app_kit::NSOpenPanel::openPanel(self.mtm());
            panel.setCanChooseDirectories(true);
            panel.setCanChooseFiles(false);
            panel.setAllowsMultipleSelection(true);
            panel.setPrompt(Some(&ns("Leave Out")));
            if panel.runModal() != objc2_app_kit::NSModalResponseOK {
                return;
            }
            let picked: Vec<PathBuf> =
                panel.URLs().iter().filter_map(|u| super::util::url_path(&u)).collect();
            self.add_exclusions(picked);
        }

        #[unsafe(method(removeExclusion:))]
        fn remove_exclusion_action(&self, _s: Option<&AnyObject>) {
            let row = self.ivars().exclusions_table.get().map_or(-1, |t| t.selectedRow());
            if row >= 0 {
                self.remove_exclusion_at(row as usize);
            }
        }

        #[unsafe(method(openFullDiskAccess:))]
        fn open_fda(&self, _s: Option<&AnyObject>) {
            open_fda_settings();
        }

        #[unsafe(method(openSpotlightSettings:))]
        fn open_spotlight(&self, _s: Option<&AnyObject>) {
            open_spotlight_settings();
        }

        #[unsafe(method(autoCheckChanged:))]
        fn auto_check_changed(&self, sender: &NSButton) {
            super::prefs::save_auto_update_check(sender.state() == NSControlStateValueOn);
        }

        #[unsafe(method(checkNow:))]
        fn check_now(&self, _s: Option<&AnyObject>) {
            updater::check(false);
        }

        #[unsafe(method(installUpdate:))]
        fn install_update(&self, _s: Option<&AnyObject>) {
            if let Status::Available(r) = updater::status() {
                updater::install(r);
            }
        }

        /// Full Disk Access may have been turned on in System Settings meanwhile.
        #[unsafe(method(windowBecameKey:))]
        fn window_became_key(&self, _n: &AnyObject) {
            self.refresh_general();
        }
    }
);

thread_local! {
    static SHARED: RefCell<Option<Retained<SettingsController>>> = const { RefCell::new(None) };
}

fn shared(mtm: MainThreadMarker) -> Retained<SettingsController> {
    SHARED.with(|s| {
        s.borrow_mut()
            .get_or_insert_with(|| SettingsController::build(mtm))
            .clone()
    })
}

fn existing() -> Option<Retained<SettingsController>> {
    SHARED.with(|s| s.borrow().clone())
}

/// Show Settings (⌘,) on the tab it was last on.
pub fn show(mtm: MainThreadMarker) {
    shared(mtm).present(None);
}

/// Show Settings › Updates.
pub fn show_updates(mtm: MainThreadMarker) {
    shared(mtm).present(Some(TAB_UPDATES));
}

/// Redraw the Updates tab after the updater's status changed (no-op if never opened).
pub fn refresh_updates() {
    if let Some(c) = existing() {
        c.refresh_updates_view();
    }
}

/// Redraw the Search tab after the index's status changed (no-op if never opened).
pub fn refresh_search() {
    if let Some(c) = existing() {
        c.refresh_search_view();
    }
}

/// Show or hide one optional sidebar item, in every window.
pub fn set_sidebar_item(mtm: MainThreadMarker, key: &str, on: bool) {
    let mut show = super::prefs::load_sidebar_show();
    show.set(key, on);
    super::prefs::save_sidebar_show(show);
    for w in super::app_delegate::FerriteAppDelegate::shared(mtm).windows() {
        w.apply_settings();
    }
}

/// Save and apply Light / Dark / Automatic, here and in a running viewer.
pub fn set_appearance(mtm: MainThreadMarker, a: Appearance) {
    super::prefs::save_appearance(a);
    super::prefs::apply_appearance(mtm);
    super::viewer_link::send_appearance(a.key());
    if let Some(c) = existing() {
        c.refresh_general();
    }
}

pub fn open_fda_settings() {
    if background_mode() {
        return;
    }
    if let Some(url) = objc2_foundation::NSURL::URLWithString(&ns(
        "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles",
    )) {
        objc2_app_kit::NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

/// System Settings › Spotlight, where Search Privacy lists the folders Spotlight skips. macOS has
/// no public way to edit that list, so Ferrite can only take you there.
pub fn open_spotlight_settings() {
    if background_mode() {
        return;
    }
    let ws = objc2_app_kit::NSWorkspace::sharedWorkspace();
    for u in [
        "x-apple.systempreferences:com.apple.Spotlight-Settings.extension",
        "x-apple.systempreferences:com.apple.preference.spotlight",
    ] {
        if let Some(url) = objc2_foundation::NSURL::URLWithString(&ns(u))
            && ws.openURL(&url)
        {
            return;
        }
    }
}

// ---------- building ----------

fn label(mtm: MainThreadMarker, s: &str) -> Retained<NSTextField> {
    NSTextField::labelWithString(&ns(s), mtm)
}

fn note(mtm: MainThreadMarker, s: &str) -> Retained<NSTextField> {
    let l = NSTextField::wrappingLabelWithString(&ns(s), mtm);
    l.setFont(Some(&NSFont::systemFontOfSize(NSFont::smallSystemFontSize())));
    l.setTextColor(Some(&NSColor::secondaryLabelColor()));
    l.setPreferredMaxLayoutWidth(WIDTH - 60.0);
    l
}

fn stack(mtm: MainThreadMarker, views: &[&NSView], vertical: bool, spacing: f64) -> Retained<NSStackView> {
    let s = NSStackView::stackViewWithViews(&NSArray::from_slice(views), mtm);
    s.setOrientation(if vertical {
        NSUserInterfaceLayoutOrientation::Vertical
    } else {
        NSUserInterfaceLayoutOrientation::Horizontal
    });
    s.setAlignment(if vertical {
        NSLayoutAttribute::Leading
    } else {
        NSLayoutAttribute::FirstBaseline
    });
    s.setSpacing(spacing);
    s
}

/// A tab's page: the views stacked top to bottom with standard margins, a fixed width.
fn page(mtm: MainThreadMarker, title: &str, views: &[&NSView]) -> Retained<NSViewController> {
    let s = stack(mtm, views, true, 14.0);
    s.setEdgeInsets(NSEdgeInsets { top: 20.0, left: 24.0, bottom: 20.0, right: 24.0 });
    s.setTranslatesAutoresizingMaskIntoConstraints(false);
    s.widthAnchor().constraintEqualToConstant(WIDTH).setActive(true);
    let vc = NSViewController::new(mtm);
    vc.setView(&s);
    vc.setTitle(Some(&ns(title)));
    vc
}

fn popup(
    mtm: MainThreadMarker,
    titles: &[&str],
    target: &AnyObject,
    action: objc2::runtime::Sel,
) -> Retained<NSPopUpButton> {
    let p = NSPopUpButton::initWithFrame_pullsDown(
        NSPopUpButton::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(160.0, 26.0)),
        false,
    );
    for t in titles {
        p.addItemWithTitle(&ns(t));
    }
    // SAFETY: target outlives the control (both owned by the settings controller).
    unsafe {
        p.setTarget(Some(target));
        p.setAction(Some(action));
    }
    p
}

fn checkbox(mtm: MainThreadMarker, title: &str, target: &AnyObject, action: objc2::runtime::Sel) -> Retained<NSButton> {
    // SAFETY: target outlives the control (both owned by the settings controller).
    unsafe { NSButton::checkboxWithTitle_target_action(&ns(title), Some(target), Some(action), mtm) }
}

fn button(mtm: MainThreadMarker, title: &str, target: &AnyObject, action: objc2::runtime::Sel) -> Retained<NSButton> {
    // SAFETY: as above.
    unsafe { NSButton::buttonWithTitle_target_action(&ns(title), Some(target), Some(action), mtm) }
}

fn heading(mtm: MainThreadMarker, s: &str) -> Retained<NSTextField> {
    let l = label(mtm, s);
    l.setFont(Some(&NSFont::boldSystemFontOfSize(13.0)));
    l
}

/// "1.0 GB", "812 MB".
fn bytes_text(n: u64) -> String {
    if n >= 1_000_000_000 {
        format!("{:.1} GB", n as f64 / 1e9)
    } else if n < 1_000_000 {
        "less than 1 MB".into()
    } else {
        format!("{} MB", (n as f64 / 1e6).round() as u64)
    }
}

fn tab(vc: &NSViewController, symbol: &str) -> Retained<NSTabViewItem> {
    let item = NSTabViewItem::tabViewItemWithViewController(vc);
    item.setImage(NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns(symbol), None).as_deref());
    item
}

impl SettingsController {
    fn build(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(SettingsIvars::default());
        // SAFETY: NSObject's init has this signature.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        let target: &AnyObject = &this;

        // General
        let appearance_popup = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(160.0, 26.0)),
            false,
        );
        for a in Appearance::ALL {
            appearance_popup.addItemWithTitle(&ns(a.title()));
        }
        // SAFETY: target outlives the control (both owned by this controller).
        unsafe {
            appearance_popup.setTarget(Some(target));
            appearance_popup.setAction(Some(sel!(appearanceChanged:)));
        }
        let appearance_row = stack(mtm, &[&label(mtm, "Appearance:"), &appearance_popup], false, 8.0);
        // SAFETY: as above.
        let dbl = unsafe {
            NSButton::checkboxWithTitle_target_action(
                &ns("Double-click opens files in Ferrite Viewer"),
                Some(target),
                Some(sel!(doubleClickChanged:)),
                mtm,
            )
        };
        let dbl_note = note(
            mtm,
            "Images, PDFs, Word and PowerPoint, Markdown, text and code, CSV, archives, fonts and 3D models. Other files open in their usual app. Off: everything opens in its usual app.",
        );
        let fda_label = label(mtm, "");
        // SAFETY: as above.
        let fda_button = unsafe {
            NSButton::buttonWithTitle_target_action(
                &ns("Open System Settings…"),
                Some(target),
                Some(sel!(openFullDiskAccess:)),
                mtm,
            )
        };
        let fda_row = stack(mtm, &[&fda_label, &fda_button], false, 8.0);
        let fda_note = note(
            mtm,
            "Full Disk Access lets Ferrite show the Trash and search your whole Mac. Turn on Ferrite in Privacy & Security › Full Disk Access, then reopen Ferrite.",
        );
        let titles: Vec<&str> = NewWindowAt::ALL.iter().map(|w| w.title()).collect();
        let new_at = popup(mtm, &titles, target, sel!(newWindowAtChanged:));
        let new_at_row = stack(mtm, &[&label(mtm, "New windows open at:"), &new_at], false, 8.0);
        let titles: Vec<&str> = VIEWS.iter().map(|v| v.1).collect();
        let view = popup(mtm, &titles, target, sel!(defaultViewChanged:));
        let view_row = stack(mtm, &[&label(mtm, "Folders open in:"), &view], false, 8.0);
        let view_note = note(mtm, "Folders whose view you've changed keep their own.");
        let new_hidden = checkbox(mtm, "Show hidden files in new windows", target, sel!(newHiddenChanged:));
        let new_preview = checkbox(mtm, "Show the preview pane in new windows", target, sel!(newPreviewChanged:));
        let general = page(
            mtm,
            "General",
            &[
                &appearance_row,
                &new_at_row,
                &view_row,
                &view_note,
                &new_hidden,
                &new_preview,
                &dbl,
                &dbl_note,
                &fda_row,
                &fda_note,
            ],
        );

        // Sidebar
        let boxes: Vec<Retained<NSButton>> = SidebarShow::ITEMS
            .iter()
            .enumerate()
            .map(|(i, (_, title))| {
                let b = checkbox(mtm, title, target, sel!(sidebarItemChanged:));
                b.setTag(i as isize);
                b
            })
            .collect();
        let mut sidebar_views: Vec<&NSView> = Vec::new();
        let sidebar_title = label(mtm, "Show these items in the sidebar:");
        sidebar_views.push(&sidebar_title);
        for b in &boxes {
            sidebar_views.push(b);
        }
        let sidebar_note = note(
            mtm,
            "Drag Favorites and Locations rows to reorder them. Drag a folder in to add it; right-click one you added to remove it.",
        );
        sidebar_views.push(&sidebar_note);
        let sidebar = page(mtm, "Sidebar", &sidebar_views);

        // Search
        let titles: Vec<&str> = Hotkey::ALL.iter().map(|h| h.title).collect();
        let hotkey = popup(mtm, &titles, target, sel!(hotkeyChanged:));
        let hotkey_row = stack(mtm, &[&label(mtm, "Quick search shortcut:"), &hotkey], false, 8.0);
        let hotkey_note = note(mtm, "Opens Ferrite's search from any app.");
        let hotkey_error = note(mtm, "");
        hotkey_error.setTextColor(Some(&NSColor::systemRedColor()));
        let index_title = heading(mtm, "Search index");
        let usage = label(mtm, "");
        let rebuild = button(mtm, "Rebuild Index", target, sel!(rebuildIndex:));
        let rebuild_row = stack(mtm, &[&usage, &rebuild], false, 12.0);
        let rebuild_note = note(
            mtm,
            "Rebuilding scans your disks again in the background. Search keeps working meanwhile.",
        );
        let excl_title = label(mtm, "Leave these folders out of search results:");
        let table = NSTableView::new(mtm);
        let col = NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), &ns("path"));
        col.setWidth(WIDTH - 60.0);
        table.addTableColumn(&col);
        table.setHeaderView(None);
        table.setUsesAlternatingRowBackgroundColors(true);
        // SAFETY: this controller lives for the whole app, longer than the table.
        unsafe {
            table.setDataSource(Some(objc2::runtime::ProtocolObject::from_ref(&*this)));
            table.setDelegate(Some(objc2::runtime::ProtocolObject::from_ref(&*this)));
        }
        let table_scroll = NSScrollView::new(mtm);
        table_scroll.setDocumentView(Some(&table));
        table_scroll.setHasVerticalScroller(true);
        table_scroll.setBorderType(objc2_app_kit::NSBorderType::BezelBorder);
        table_scroll.setTranslatesAutoresizingMaskIntoConstraints(false);
        table_scroll.widthAnchor().constraintEqualToConstant(WIDTH - 48.0).setActive(true);
        table_scroll.heightAnchor().constraintEqualToConstant(110.0).setActive(true);
        let add = button(mtm, "Add Folder…", target, sel!(addExclusion:));
        let remove = button(mtm, "Remove", target, sel!(removeExclusion:));
        let excl_buttons = stack(mtm, &[&add, &remove], false, 8.0);
        let excl_note = note(mtm, "Searching inside one of these folders still finds what's in it.");
        let spot_title = heading(mtm, "Spotlight");
        let spot_button = button(mtm, "Open Spotlight Settings…", target, sel!(openSpotlightSettings:));
        let spot_note = note(
            mtm,
            "A folder that changes constantly (code, builds, agents) can keep Spotlight busy and slow your Mac. Choose Search Privacy…, click +, and pick the folder to stop Spotlight indexing it; remove it there to turn indexing back on. Ferrite's own search is not affected.",
        );
        let search = page(
            mtm,
            "Search",
            &[
                &hotkey_row,
                &hotkey_note,
                &hotkey_error,
                &index_title,
                &rebuild_row,
                &rebuild_note,
                &excl_title,
                &table_scroll,
                &excl_buttons,
                &excl_note,
                &spot_title,
                &spot_button,
                &spot_note,
            ],
        );

        // Updates
        let version = label(mtm, "");
        version.setFont(Some(&NSFont::boldSystemFontOfSize(13.0)));
        // SAFETY: as above.
        let auto = unsafe {
            NSButton::checkboxWithTitle_target_action(
                &ns("Check for updates automatically (once a day)"),
                Some(target),
                Some(sel!(autoCheckChanged:)),
                mtm,
            )
        };
        // SAFETY: as above.
        let check = unsafe {
            NSButton::buttonWithTitle_target_action(
                &ns("Check Now"),
                Some(target),
                Some(sel!(checkNow:)),
                mtm,
            )
        };
        let status = NSTextField::wrappingLabelWithString(&ns(""), mtm);
        status.setPreferredMaxLayoutWidth(WIDTH - 160.0);
        let check_row = stack(mtm, &[&check, &status], false, 10.0);
        let notes_scroll = NSTextView::scrollableTextView(mtm);
        // SAFETY: scrollableTextView's document view is an NSTextView.
        let notes: Retained<NSTextView> = unsafe {
            Retained::cast_unchecked(notes_scroll.documentView().expect("text view"))
        };
        notes.setEditable(false);
        notes.setTextContainerInset(NSSize::new(6.0, 6.0));
        notes_scroll.setBorderType(objc2_app_kit::NSBorderType::BezelBorder);
        notes_scroll.setTranslatesAutoresizingMaskIntoConstraints(false);
        notes_scroll.widthAnchor().constraintEqualToConstant(WIDTH - 48.0).setActive(true);
        notes_scroll.heightAnchor().constraintEqualToConstant(170.0).setActive(true);
        // SAFETY: as above.
        let install = unsafe {
            NSButton::buttonWithTitle_target_action(
                &ns("Install and Relaunch"),
                Some(target),
                Some(sel!(installUpdate:)),
                mtm,
            )
        };
        install.setKeyEquivalent(&ns("\r"));
        let way_note = NSTextField::wrappingLabelWithString(&ns(""), mtm);
        way_note.setSelectable(true);
        way_note.setPreferredMaxLayoutWidth(WIDTH - 48.0);
        let updates = page(
            mtm,
            "Updates",
            &[&version, &auto, &check_row, &notes_scroll, &install, &way_note],
        );

        let tabs = NSTabViewController::new(mtm);
        tabs.setTabStyle(NSTabViewControllerTabStyle::Toolbar);
        tabs.addTabViewItem(&tab(&general, "gearshape"));
        tabs.addTabViewItem(&tab(&sidebar, "sidebar.left"));
        tabs.addTabViewItem(&tab(&search, "magnifyingglass"));
        tabs.addTabViewItem(&tab(&updates, "arrow.triangle.2.circlepath"));
        let window = NSWindow::windowWithContentViewController(&tabs);
        window.setStyleMask(NSWindowStyleMask::Titled | NSWindowStyleMask::Closable);
        // SAFETY: plain setter; the window is kept by this controller.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setToolbarStyle(objc2_app_kit::NSWindowToolbarStyle::Preference);
        // SAFETY: the selector exists on this, which lives for the whole app.
        unsafe {
            NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                &this,
                sel!(windowBecameKey:),
                Some(objc2_app_kit::NSWindowDidBecomeKeyNotification),
                Some(&window),
            );
        }

        let iv = this.ivars();
        let _ = iv.window.set(window);
        let _ = iv.tabs.set(tabs);
        let _ = iv.appearance.set(appearance_popup);
        let _ = iv.double_click.set(dbl);
        let _ = iv.new_window_at.set(new_at);
        let _ = iv.default_view.set(view);
        let _ = iv.new_hidden.set(new_hidden);
        let _ = iv.new_preview.set(new_preview);
        let _ = iv.sidebar_boxes.set(boxes);
        let _ = iv.hotkey.set(hotkey);
        let _ = iv.hotkey_error.set(hotkey_error);
        let _ = iv.index_usage.set(usage);
        let _ = iv.rebuild.set(rebuild);
        let _ = iv.rebuild_note.set(rebuild_note);
        let _ = iv.exclusions_table.set(table);
        let _ = iv.remove_exclusion.set(remove);
        *iv.exclusions.borrow_mut() = super::prefs::load_search_exclusions();
        let _ = iv.fda_label.set(fda_label);
        let _ = iv.fda_button.set(fda_button);
        let _ = iv.version.set(version);
        let _ = iv.auto_check.set(auto);
        let _ = iv.check_now.set(check);
        let _ = iv.status.set(status);
        let _ = iv.notes_scroll.set(notes_scroll);
        let _ = iv.notes.set(notes);
        let _ = iv.install.set(install);
        let _ = iv.way_note.set(way_note);
        this.refresh_general();
        this.refresh_sidebar();
        this.refresh_search_view();
        this.refresh_updates_view();
        this
    }

    fn present(&self, tab: Option<isize>) {
        let Some(w) = self.ivars().window.get() else { return };
        if let (Some(t), Some(tabs)) = (tab, self.ivars().tabs.get()) {
            tabs.setSelectedTabViewItemIndex(t);
        }
        self.refresh_general();
        self.refresh_sidebar();
        self.refresh_search_view();
        self.refresh_updates_view();
        if background_mode() {
            w.orderBack(None);
        } else {
            if !w.isVisible() {
                w.center();
            }
            w.makeKeyAndOrderFront(None);
        }
    }

    fn refresh_general(&self) {
        let iv = self.ivars();
        let a = super::prefs::load_appearance();
        if let Some(p) = iv.appearance.get() {
            let i = Appearance::ALL.iter().position(|x| *x == a).unwrap_or(0);
            p.selectItemAtIndex(i as isize);
        }
        if let Some(b) = iv.double_click.get() {
            b.setState(on_off(super::prefs::load_double_click_viewer()));
        }
        if let Some(p) = iv.new_window_at.get() {
            let w = super::prefs::load_new_window_at();
            p.selectItemAtIndex(NewWindowAt::ALL.iter().position(|x| *x == w).unwrap_or(0) as isize);
        }
        if let Some(p) = iv.default_view.get() {
            let v = super::prefs::load_default_view();
            p.selectItemAtIndex(VIEWS.iter().position(|x| x.0 == v).unwrap_or(1) as isize);
        }
        if let Some(b) = iv.new_hidden.get() {
            b.setState(on_off(super::prefs::load_hidden()));
        }
        if let Some(b) = iv.new_preview.get() {
            b.setState(on_off(super::prefs::load_show_preview()));
        }
        let fda = super::index_service::has_full_disk_access();
        if let Some(l) = iv.fda_label.get() {
            l.setStringValue(&ns(if fda {
                "Full Disk Access: On"
            } else {
                "Full Disk Access: Off"
            }));
        }
        if let Some(b) = iv.fda_button.get() {
            b.setHidden(fda);
        }
    }

    fn refresh_sidebar(&self) {
        let show = super::prefs::load_sidebar_show();
        for (b, (key, _)) in self.ivars().sidebar_boxes.get().into_iter().flatten().zip(SidebarShow::ITEMS) {
            b.setState(on_off(show.get(key)));
        }
    }

    fn refresh_search_view(&self) {
        let iv = self.ivars();
        if let Some(p) = iv.hotkey.get() {
            let h = super::prefs::load_hotkey();
            p.selectItemAtIndex(Hotkey::ALL.iter().position(|x| *x == h).unwrap_or(0) as isize);
        }
        if let Some(e) = iv.hotkey_error.get() {
            e.setHidden(e.stringValue().length() == 0);
        }
        let rebuilding = matches!(super::index_service::status(), super::index_service::Status::Refreshing { .. });
        let scanning = matches!(
            super::index_service::status(),
            super::index_service::Status::Starting | super::index_service::Status::Indexing { .. }
        );
        let usage = super::index_service::index_usage();
        let text = match (usage, scanning) {
            (None, _) => "No search index".to_string(),
            (Some(_), true) => super::index_service::status_text(),
            (Some((n, b)), false) => {
                format!("{} items, {} on disk", crate::model::settings_group(n), bytes_text(b))
            }
        };
        if let Some(l) = iv.index_usage.get() {
            l.setStringValue(&ns(&text));
        }
        if let Some(b) = iv.rebuild.get() {
            b.setEnabled(usage.is_some() && !rebuilding && !scanning);
        }
        if let Some(n) = iv.rebuild_note.get() {
            n.setStringValue(&ns(if rebuilding {
                "Rebuilding the index in the background. Search keeps working meanwhile."
            } else {
                "Rebuilding scans your disks again in the background. Search keeps working meanwhile."
            }));
        }
        if let Some(t) = iv.exclusions_table.get() {
            t.reloadData();
        }
        self.refresh_exclusion_buttons();
    }

    fn exclusion_text(&self, row: NSInteger) -> Option<Retained<AnyObject>> {
        let list = self.ivars().exclusions.borrow();
        let p = list.get(usize::try_from(row).ok()?)?;
        let text = p
            .strip_prefix(super::util::home())
            .map_or_else(|_| p.display().to_string(), |r| format!("~/{}", r.display()));
        Some(ns(&text).into_super().into_super())
    }

    fn refresh_exclusion_buttons(&self) {
        let iv = self.ivars();
        let selected = iv.exclusions_table.get().is_some_and(|t| t.selectedRow() >= 0);
        if let Some(b) = iv.remove_exclusion.get() {
            b.setEnabled(selected);
        }
    }

    fn choose_hotkey(&self, h: Hotkey) {
        let before = super::prefs::load_hotkey();
        let err = match super::quick_panel::apply_hotkey(h) {
            Ok(()) => {
                super::prefs::save_hotkey(h);
                String::new()
            }
            Err(e) => {
                // Put the shortcut that worked back.
                let _ = super::quick_panel::apply_hotkey(before);
                e
            }
        };
        if let Some(l) = self.ivars().hotkey_error.get() {
            l.setStringValue(&ns(&err));
        }
        self.refresh_search_view();
    }

    fn start_rebuild(&self) {
        super::index_service::rebuild_all();
        self.refresh_search_view();
    }

    fn add_exclusions(&self, picked: Vec<PathBuf>) {
        {
            let mut list = self.ivars().exclusions.borrow_mut();
            for p in picked {
                if !p.as_os_str().is_empty() && !list.contains(&p) {
                    list.push(p);
                }
            }
            list.sort();
            super::prefs::save_search_exclusions(&list);
        }
        self.refresh_search_view();
    }

    fn remove_exclusion_at(&self, i: usize) {
        {
            let mut list = self.ivars().exclusions.borrow_mut();
            if i < list.len() {
                list.remove(i);
            }
            super::prefs::save_search_exclusions(&list);
        }
        if let Some(t) = self.ivars().exclusions_table.get() {
            // SAFETY: plain selection change on the table this controller owns.
            unsafe { t.deselectAll(None) };
        }
        self.refresh_search_view();
    }

    fn refresh_updates_view(&self) {
        let iv = self.ivars();
        let st = updater::status();
        let way = updater::way();
        if let Some(v) = iv.version.get() {
            v.setStringValue(&ns(&format!("Ferrite {}", updater::current())));
        }
        if let Some(b) = iv.auto_check.get() {
            b.setState(on_off(super::prefs::load_auto_update_check()));
        }
        if let Some(b) = iv.check_now.get() {
            b.setEnabled(!updater::busy());
        }
        let text = match &st {
            Status::Idle => String::new(),
            Status::Checking => "Checking for updates…".into(),
            Status::UpToDate(v) => format!("You have the latest version ({v})."),
            Status::Available(r) => format!("Ferrite {} is available.", r.version),
            Status::Working(r, what) => format!("{what} Ferrite {}…", r.version),
            Status::Installed(v) => format!("Ferrite {v} is installed. Relaunching…"),
            Status::DmgOpened(v) => format!(
                "Ferrite {v} is downloaded and checked. Drag it from the window that opened to Applications."
            ),
            Status::Failed(e) => e.clone(),
        };
        if let Some(s) = iv.status.get() {
            s.setStringValue(&ns(&text));
        }
        let rel = match &st {
            Status::Available(r) | Status::Working(r, _) => Some(r),
            _ => None,
        };
        if let (Some(scroll), Some(tv)) = (iv.notes_scroll.get(), iv.notes.get()) {
            scroll.setHidden(rel.is_none());
            tv.setString(&ns(rel.map_or("", |r| r.notes.as_str())));
        }
        let available = matches!(st, Status::Available(_));
        if let Some(b) = iv.install.get() {
            b.setHidden(!available || way == InstallWay::Homebrew);
            b.setTitle(&ns(match way {
                InstallWay::Replace => "Install and Relaunch",
                _ => "Download…",
            }));
        }
        let note = match (&way, available) {
            (InstallWay::Homebrew, _) => {
                "Ferrite was installed with Homebrew, so update it there:\nbrew upgrade --cask ferrite".to_string()
            }
            (InstallWay::OpenDmg(why), true) => why.clone(),
            _ => String::new(),
        };
        if let Some(n) = iv.way_note.get() {
            n.setStringValue(&ns(&note));
            n.setHidden(note.is_empty());
        }
    }
}

fn on_off(on: bool) -> isize {
    if on { NSControlStateValueOn } else { NSControlStateValueOff }
}

// ---------- background checks ----------

/// Settings as drawn, for the test driver (JSON object fields).
pub fn test_report() -> String {
    let Some(c) = existing() else {
        return "\"settings_open\":false".into();
    };
    let iv = c.ivars();
    let mtm = c.mtm();
    let effective = objc2_app_kit::NSApplication::sharedApplication(mtm)
        .effectiveAppearance()
        .name()
        .to_string();
    let txt = |f: Option<&Retained<NSTextField>>| f.map(|f| f.stringValue().to_string()).unwrap_or_default();
    let hidden = |v: Option<&NSView>| v.is_none_or(|v| v.isHidden());
    let j = super::testdriver::json_str;
    format!(
        "\"settings_open\":true,\"settings_visible\":{},\"tabs\":{},\"new_window_at\":{},\"default_view\":{},\"new_hidden\":{},\"new_preview\":{},\"sidebar_checked\":{},\"hotkey\":{},\"hotkey_error\":{},\"index_usage\":{},\"rebuild_enabled\":{},\"exclusions\":{},\"tab\":{},\"appearance_popup\":{},\"effective_appearance\":{},\"double_click\":{},\"fda\":{},\"version\":{},\"auto_check\":{},\"status\":{},\"notes_shown\":{},\"install_shown\":{},\"install_title\":{},\"way_note\":{},\"update\":{}",
        iv.window.get().is_some_and(|w| w.isVisible()),
        {
            let names: Vec<String> = iv
                .tabs
                .get()
                .map(|t| t.tabViewItems().iter().map(|i| j(&i.label().to_string())).collect())
                .unwrap_or_default();
            format!("[{}]", names.join(","))
        },
        j(&iv.new_window_at.get().and_then(|p| p.titleOfSelectedItem()).map(|s| s.to_string()).unwrap_or_default()),
        j(&iv.default_view.get().and_then(|p| p.titleOfSelectedItem()).map(|s| s.to_string()).unwrap_or_default()),
        iv.new_hidden.get().is_some_and(|b| b.state() == NSControlStateValueOn),
        iv.new_preview.get().is_some_and(|b| b.state() == NSControlStateValueOn),
        {
            let on: Vec<String> = iv
                .sidebar_boxes
                .get()
                .into_iter()
                .flatten()
                .zip(SidebarShow::ITEMS)
                .filter(|(b, _)| b.state() == NSControlStateValueOn)
                .map(|(_, (k, _))| j(k))
                .collect();
            format!("[{}]", on.join(","))
        },
        j(&iv.hotkey.get().and_then(|p| p.titleOfSelectedItem()).map(|s| s.to_string()).unwrap_or_default()),
        j(&txt(iv.hotkey_error.get())),
        j(&txt(iv.index_usage.get())),
        iv.rebuild.get().is_some_and(|b| b.isEnabled()),
        {
            let list: Vec<String> =
                iv.exclusions.borrow().iter().map(|p| j(&p.to_string_lossy())).collect();
            format!("[{}]", list.join(","))
        },
        iv.tabs.get().map_or(-1, |t| t.selectedTabViewItemIndex()),
        j(&iv.appearance.get().and_then(|p| p.titleOfSelectedItem()).map(|s| s.to_string()).unwrap_or_default()),
        j(&effective),
        iv.double_click.get().is_some_and(|b| b.state() == NSControlStateValueOn),
        j(&txt(iv.fda_label.get())),
        j(&txt(iv.version.get())),
        iv.auto_check.get().is_some_and(|b| b.state() == NSControlStateValueOn),
        j(&txt(iv.status.get())),
        !hidden(iv.notes_scroll.get().map(|v| &***v)),
        !hidden(iv.install.get().map(|v| &****v)),
        j(&iv.install.get().map(|b| b.title().to_string()).unwrap_or_default()),
        j(&txt(iv.way_note.get())),
        j(&updater::test_report()),
    )
}

/// Change a setting as its control would (background checks), then redraw.
pub fn test_set(what: &str, value: &str) {
    let Some(c) = existing() else { return };
    match what {
        "appearance" => {
            let a = crate::model::Appearance::from_key(value);
            set_appearance(c.mtm(), a);
        }
        "doubleclick" => super::prefs::save_double_click_viewer(value == "on"),
        "newwindow" => super::prefs::save_new_window_at(NewWindowAt::from_key(value)),
        "view" => {
            let v = VIEWS.iter().find(|v| v.1.eq_ignore_ascii_case(value)).map_or(ViewMode::List, |v| v.0);
            super::prefs::save_default_view(v);
        }
        "hidden" => super::prefs::save_hidden(value == "on"),
        "preview" => super::prefs::save_show_preview(value == "on"),
        "sidebar" => {
            // "sidebar <key> on|off"
            let mut it = value.split_whitespace();
            if let (Some(k), Some(v)) = (it.next(), it.next()) {
                set_sidebar_item(c.mtm(), k, v == "on");
            }
        }
        "hotkey" => c.choose_hotkey(Hotkey::from_key(value)),
        "exclude-add" => c.add_exclusions(vec![PathBuf::from(value)]),
        "exclude-remove" => {
            let i = c.ivars().exclusions.borrow().iter().position(|p| p == std::path::Path::new(value));
            if let Some(i) = i {
                c.remove_exclusion_at(i);
            }
        }
        "rebuild" => c.start_rebuild(),
        "tab" => {
            if let (Some(t), Ok(i)) = (c.ivars().tabs.get(), value.parse::<isize>()) {
                t.setSelectedTabViewItemIndex(i);
            }
        }
        "autocheck" => super::prefs::save_auto_update_check(value == "on"),
        "checknow" => updater::check(false),
        "install" => {
            if let Status::Available(r) = updater::status() {
                updater::install(r);
            }
        }
        _ => {}
    }
    c.refresh_general();
    c.refresh_sidebar();
    c.refresh_search_view();
    c.refresh_updates_view();
}
