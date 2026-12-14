//! One browser window. The controller is the window's delegate, so menu actions reach it through
//! the responder chain (view → window → window delegate).

use super::app_delegate::FerriteAppDelegate;
use super::content::{ContentCallbacks, ContentView, in_background};
use super::gallery_view::GalleryView;
use super::icon_view::IconController;
use super::list_view::ListController;
use super::pathbar::PathBar;
use super::prefs;
use super::preview_pane::PreviewPane;
use super::sidebar::SidebarController;
use super::util::{display_name, file_url, home, ns};
use super::watcher::{Change, FolderWatcher};
use crate::model::{BrowserState, SidebarItem, ViewMode, nearest_existing_ancestor};
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, NSObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSBackingStoreType, NSMenuDelegate, NSMenuItem, NSSplitViewController, NSSplitViewItem,
    NSTextField, NSToolbarDelegate, NSView, NSViewController, NSWindow, NSWindowDelegate,
    NSWindowStyleMask,
};
use objc2_foundation::{
    MainThreadMarker, NSNotification, NSObjectProtocol, NSPoint, NSRect, NSSize,
};
use std::cell::{Cell, OnceCell, RefCell};
use std::path::{Path, PathBuf};

/// Preview pane width limits (points) and how long it takes to open or close.
const PANE_MIN: f64 = 220.0;
const PANE_MAX: f64 = 520.0;
const PANE_ANIMATION_S: f64 = 0.15;

type AfterLoad = Box<dyn FnOnce(&BrowserWindowController)>;

/// A whole-disk search in progress; its results replace the folder listing while active.
/// What a results list shows: typed search, Recents, or one tag.
#[derive(Clone, PartialEq)]
enum Source {
    Text,
    Recents,
    Tag(String),
    /// Every Trash folder's contents.
    Trash,
}

struct Search {
    source: Source,
    text: String,
    /// Chips the user removed (parsed from the text but unwanted) and added from Filters.
    removed: Vec<query::Chip>,
    extra: Vec<query::Chip>,
    folder_scope: bool,
    /// The folder the search started in (the "Folder" scope, and where Escape returns).
    folder: PathBuf,
    include_system: bool,
    chips: Vec<query::Chip>,
    results: std::sync::Arc<Vec<fs_core::Entry>>,
    prev_selection: Vec<PathBuf>,
}

pub struct WindowIvars {
    state: RefCell<BrowserState>,
    window: OnceCell<Retained<NSWindow>>,
    /// Sidebar | main area. The main area holds `inner` (content | preview pane) below the
    /// toolbar, so the toolbar band spans the window and the pane never runs up beside it.
    split: OnceCell<Retained<super::split::GrabSplitController>>,
    inner: OnceCell<Retained<super::split::GrabSplitController>>,
    /// The pane is opening or closing: its interim widths are not the user's.
    pane_motion: RefCell<crate::model::PaneMotion>,
    /// The pane has been opened in this window (so its item remembers the user's width).
    pane_sized: Cell<bool>,
    /// "Trash" with an Empty Trash button above the list while the Trash is shown.
    trash_bar: OnceCell<super::search_bar::TrashBar>,
    content: OnceCell<Retained<NSView>>,
    placeholder: OnceCell<Retained<NSTextField>>,
    sidebar: OnceCell<Retained<SidebarController>>,
    list: OnceCell<Retained<ListController>>,
    icon: OnceCell<Retained<IconController>>,
    gallery: OnceCell<std::rc::Rc<GalleryView>>,
    /// The preview pane (third split item) and whether this window shows it.
    preview: OnceCell<Retained<PreviewPane>>,
    preview_item: OnceCell<Retained<NSSplitViewItem>>,
    show_preview: Cell<bool>,
    pathbar: OnceCell<PathBar>,
    toolbar: OnceCell<Retained<objc2_app_kit::NSToolbar>>,
    /// Number of items currently shown (after search filtering), for the status bar.
    shown_count: Cell<usize>,
    /// Shared, delegate-driven right-click menu for all views.
    context_menu: OnceCell<Retained<objc2_app_kit::NSMenu>>,
    ql_source: OnceCell<Retained<super::quicklook::QuickLookSource>>,
    /// Benchmarks: wall-clock time (Unix seconds) the window first showed a listing, and how long
    /// the last search filter took on the main thread.
    first_listing_epoch: Cell<f64>,
    last_put_back: RefCell<String>,
    last_filter_ms: Cell<f64>,
    /// FSEvents watch on the shown folder; replaced on every navigation.
    watcher: RefCell<Option<FolderWatcher>>,
    /// One per Trash folder: the Trash list and the sidebar's full/empty icon follow changes
    /// made by Finder, the Dock or other apps, not only Ferrite's own.
    trash_watchers: RefCell<Vec<FolderWatcher>>,
    /// The view currently installed in the content area.
    installed: Cell<Option<ViewMode>>,
    /// Bumped on every load; results from older loads are dropped.
    generation: std::cell::Cell<u64>,
    /// Last listing of the current folder (unfiltered), so typing in search doesn't re-read disk.
    entries: RefCell<std::sync::Arc<Vec<fs_core::Entry>>>,
    /// Run once after the next listing is shown (select a new folder, start renaming, …).
    after_load: RefCell<Option<AfterLoad>>,
    /// Where each folder was left (scroll offset, selection), so Back, Forward and Enclosing
    /// Folder reopen it at the same spot.
    positions: RefCell<std::collections::HashMap<PathBuf, (f64, Vec<PathBuf>)>>,
    /// The next location change is a Back / Forward / Enclosing step: restore its position.
    restore_position: Cell<bool>,
    /// Text in the toolbar search field. Until M2's whole-disk search, it filters this folder.
    filter: RefCell<String>,
    search_bar: OnceCell<super::search_bar::SearchBar>,
    search: RefCell<Option<Search>>,
    search_gen: Cell<u64>,
    /// Benchmarks: when the search text last changed, and how long until its results showed.
    search_t0: Cell<Option<std::time::Instant>>,
    last_search_ui_ms: Cell<f64>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "FerriteBrowserWindowController"]
    #[ivars = WindowIvars]
    pub struct BrowserWindowController;

    unsafe impl NSObjectProtocol for BrowserWindowController {}

    unsafe impl NSToolbarDelegate for BrowserWindowController {
        #[unsafe(method_id(toolbarDefaultItemIdentifiers:))]
        fn toolbar_default(&self, _tb: &objc2_app_kit::NSToolbar) -> Retained<objc2_foundation::NSArray<objc2_foundation::NSString>> {
            super::toolbar::default_items()
        }

        #[unsafe(method_id(toolbarAllowedItemIdentifiers:))]
        fn toolbar_allowed(&self, _tb: &objc2_app_kit::NSToolbar) -> Retained<objc2_foundation::NSArray<objc2_foundation::NSString>> {
            super::toolbar::default_items()
        }

        #[unsafe(method_id(toolbar:itemForItemIdentifier:willBeInsertedIntoToolbar:))]
        fn toolbar_item(
            &self,
            _tb: &objc2_app_kit::NSToolbar,
            id: &objc2_foundation::NSString,
            _insert: bool,
        ) -> Option<Retained<objc2_app_kit::NSToolbarItem>> {
            super::toolbar::make_item(self.mtm(), id, self)
        }
    }

    unsafe impl NSMenuDelegate for BrowserWindowController {
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &objc2_app_kit::NSMenu) {
            if self.ivars().pathbar.get().is_some_and(|b| b.owns_menu(menu)) {
                menu.removeAllItems();
                super::context_menu::fill_path_bar_menu(self.mtm(), menu);
                return;
            }
            self.fill_context_menu(menu);
        }
    }

    unsafe impl NSWindowDelegate for BrowserWindowController {
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _n: &NSNotification) {
            // Release on the next run-loop turn, not while AppKit is still talking to us.
            let me = self.retain();
            *self.ivars().watcher.borrow_mut() = None;
            self.ivars().trash_watchers.borrow_mut().clear();
            if let Some(p) = self.ivars().preview.get() {
                p.clear();
            }
            super::quicklook::release_if_ours(self.mtm(), self.ivars().ql_source.get().map(|s| &**s));
            // SAFETY: removing ourselves as an observer.
            unsafe { objc2_app_kit::NSWorkspace::sharedWorkspace().notificationCenter().removeObserver(self) };
            // SAFETY: removing ourselves as an observer.
            unsafe { objc2_foundation::NSNotificationCenter::defaultCenter().removeObserver(self) };
            let delegate = FerriteAppDelegate::shared(self.mtm());
            delegate.forget_window(&me);
            super::util::release_later(me);
        }
    }

    impl BrowserWindowController {
        #[unsafe(method(goBack:))]
        fn go_back(&self, _s: Option<&AnyObject>) {
            self.history_step(false);
        }

        #[unsafe(method(goForward:))]
        fn go_forward(&self, _s: Option<&AnyObject>) {
            self.history_step(true);
        }

        #[unsafe(method(goEnclosing:))]
        fn go_enclosing(&self, _s: Option<&AnyObject>) {
            let up = self.ivars().state.borrow().enclosing();
            if let Some(up) = up {
                let from = self.location();
                if !self.ivars().positions.borrow().contains_key(&up) {
                    // Never been there: at least select the folder just left, as Finder does.
                    self.select_after_load(from);
                }
                self.ivars().restore_position.set(true);
                self.navigate(up);
            }
        }

        #[unsafe(method(goHome:))]
        fn go_home(&self, _s: Option<&AnyObject>) {
            self.navigate(home());
        }
        #[unsafe(method(goDocuments:))]
        fn go_documents(&self, _s: Option<&AnyObject>) {
            self.navigate(home().join("Documents"));
        }
        #[unsafe(method(goDesktop:))]
        fn go_desktop(&self, _s: Option<&AnyObject>) {
            self.navigate(home().join("Desktop"));
        }
        #[unsafe(method(goDownloads:))]
        fn go_downloads(&self, _s: Option<&AnyObject>) {
            self.navigate(home().join("Downloads"));
        }
        #[unsafe(method(goApplications:))]
        fn go_applications(&self, _s: Option<&AnyObject>) {
            self.navigate(PathBuf::from("/Applications"));
        }
        #[unsafe(method(goICloud:))]
        fn go_icloud(&self, _s: Option<&AnyObject>) {
            self.navigate(home().join("Library/Mobile Documents/com~apple~CloudDocs"));
        }

        #[unsafe(method(viewAsIcons:))]
        fn view_as_icons(&self, _s: Option<&AnyObject>) {
            self.set_view(ViewMode::Icon);
        }
        #[unsafe(method(viewAsList:))]
        fn view_as_list(&self, _s: Option<&AnyObject>) {
            self.set_view(ViewMode::List);
        }
        #[unsafe(method(viewAsGallery:))]
        fn view_as_gallery(&self, _s: Option<&AnyObject>) {
            self.set_view(ViewMode::Gallery);
        }
        #[unsafe(method(navSegment:))]
        fn nav_segment(&self, sender: &objc2_app_kit::NSSegmentedControl) {
            if sender.selectedSegment() == 0 {
                self.history_step(false);
            } else {
                self.history_step(true);
            }
        }

        #[unsafe(method(viewSegment:))]
        fn view_segment(&self, sender: &objc2_app_kit::NSSegmentedControl) {
            self.set_view(match sender.selectedSegment() {
                0 => ViewMode::Icon,
                2 => ViewMode::Gallery,
                _ => ViewMode::List,
            });
        }

        #[unsafe(method(sortByTag:))]
        fn sort_by_tag(&self, sender: &NSMenuItem) {
            self.sort_by_choice(sender.tag());
        }

        #[unsafe(method(pathClicked:))]
        fn path_clicked(&self, sender: &objc2_app_kit::NSPathControl) {
            self.follow_path_click(sender);
        }

        #[unsafe(method(volumeDidUnmount:))]
        fn volume_did_unmount(&self, n: &NSNotification) {
            self.volume_unmounted(n);
        }

        #[unsafe(method(searchChanged:))]
        fn search_changed(&self, sender: &objc2_app_kit::NSSearchField) {
            self.set_search_text(sender.stringValue().to_string());
        }

        #[unsafe(method(searchScope:))]
        fn search_scope_action(&self, sender: &objc2_app_kit::NSSegmentedControl) {
            self.set_search_scope(sender.selectedSegment() == 1);
        }

        #[unsafe(method(removeSearchChip:))]
        fn remove_chip_action(&self, sender: &objc2_app_kit::NSButton) {
            self.remove_search_chip(sender.tag() as usize);
        }

        #[unsafe(method(searchFilters:))]
        fn search_filters_action(&self, sender: &objc2_app_kit::NSButton) {
            self.show_filters_menu(sender);
        }

        #[unsafe(method(addSearchFilter:))]
        fn add_filter_action(&self, sender: &NSMenuItem) {
            self.add_search_filter(sender.tag() as usize);
        }

        #[unsafe(method(toggleSearchSystem:))]
        fn toggle_system_action(&self, sender: &objc2_app_kit::NSButton) {
            self.set_search_system(sender.state() == 1);
        }

        #[unsafe(method(saveSearch:))]
        fn save_search_action(&self, _s: Option<&AnyObject>) {
            self.save_search();
        }

        #[unsafe(method(showInEnclosingFolder:))]
        fn show_enclosing_action(&self, _s: Option<&AnyObject>) {
            self.show_in_enclosing_folder();
        }

        #[unsafe(method(getInfo:))]
        fn get_info_action(&self, _s: Option<&AnyObject>) {
            self.show_info();
        }

        #[unsafe(method(moveToTrash:))]
        fn move_to_trash(&self, _s: Option<&AnyObject>) {
            self.trash_selection();
        }
        #[unsafe(method(newFolder:))]
        fn new_folder_action(&self, _s: Option<&AnyObject>) {
            self.make_new_folder();
        }
        #[unsafe(method(renameSelection:))]
        fn rename_action(&self, _s: Option<&AnyObject>) {
            self.start_rename();
        }
        #[unsafe(method(duplicateSelection:))]
        fn duplicate_action(&self, _s: Option<&AnyObject>) {
            self.duplicate_selection();
        }
        #[unsafe(method(makeAlias:))]
        fn make_alias_action(&self, _s: Option<&AnyObject>) {
            self.alias_selection();
        }
        #[unsafe(method(compressSelection:))]
        fn compress_action(&self, _s: Option<&AnyObject>) {
            self.compress_selection();
        }
        #[unsafe(method(copyPath:))]
        fn copy_path_action(&self, _s: Option<&AnyObject>) {
            self.copy_paths();
        }
        #[unsafe(method(copyLocationPath:))]
        fn copy_location_path_action(&self, _s: Option<&AnyObject>) {
            self.copy_location_path();
        }
        #[unsafe(method(addToFavorites:))]
        fn add_to_favorites_action(&self, _s: Option<&AnyObject>) {
            self.add_selection_to_favorites();
        }
        #[unsafe(method(removeFromFavorites:))]
        fn remove_from_favorites_action(&self, _s: Option<&AnyObject>) {
            self.remove_selection_from_favorites();
        }
        #[unsafe(method(shareSelection:))]
        fn share_action(&self, _s: Option<&AnyObject>) {
            self.share_selection();
        }
        #[unsafe(method(openWithApp:))]
        fn open_with_app(&self, sender: &NSMenuItem) {
            self.open_with_item(sender);
        }
        #[unsafe(method(openWithOther:))]
        fn open_with_other(&self, _s: Option<&AnyObject>) {
            self.open_with_chooser();
        }
        #[unsafe(method(toggleTag:))]
        fn toggle_tag(&self, sender: &NSMenuItem) {
            self.toggle_tag_index(sender.tag());
        }
        #[unsafe(method(quickLook:))]
        fn quick_look(&self, _s: Option<&AnyObject>) {
            self.toggle_quick_look();
        }

        // Quick Look panel control (the panel finds us through the responder chain).
        #[unsafe(method(acceptsPreviewPanelControl:))]
        fn accepts_ql(&self, _p: Option<&AnyObject>) -> bool {
            true
        }
        #[unsafe(method(beginPreviewPanelControl:))]
        fn begin_ql(&self, panel: &objc2_quick_look_ui::QLPreviewPanel) {
            self.ql_begin(panel);
        }
        #[unsafe(method(endPreviewPanelControl:))]
        fn end_ql(&self, panel: &objc2_quick_look_ui::QLPreviewPanel) {
            super::quicklook::detach(panel);
        }

        // Services (e.g. "New Terminal at Folder") act on the selected files.
        #[unsafe(method(validRequestorForSendType:returnType:))]
        fn valid_requestor(&self, send: Option<&objc2_foundation::NSString>, ret: Option<&objc2_foundation::NSString>) -> *mut AnyObject {
            self.services_requestor(send, ret)
        }
        #[unsafe(method(writeSelectionToPasteboard:types:))]
        fn write_selection(&self, pb: &objc2_app_kit::NSPasteboard, _types: &objc2_foundation::NSArray<objc2_foundation::NSString>) -> bool {
            self.write_selection_to(pb)
        }

        #[unsafe(method(copy:))]
        fn copy_action(&self, _s: Option<&AnyObject>) {
            self.copy_selection();
        }

        #[unsafe(method(paste:))]
        fn paste_action(&self, _s: Option<&AnyObject>) {
            self.paste_here(fs_core::DropOp::Copy);
        }

        #[unsafe(method(moveItemHere:))]
        fn move_here_action(&self, _s: Option<&AnyObject>) {
            self.paste_here(fs_core::DropOp::Move);
        }

        #[unsafe(method(emptyTrash:))]
        fn empty_trash_action(&self, _s: Option<&AnyObject>) {
            super::disk_tools::empty_trash_flow(false, move |msg| {
                if msg.contains("couldn't") && !super::util::background_mode() {
                    super::util::show_error("Some items couldn't be deleted", &msg);
                }
                // Every window: another one may be showing the Trash (and its bar).
                let mtm = MainThreadMarker::new().expect("main");
                for w in FerriteAppDelegate::shared(mtm).windows() {
                    w.trash_changed();
                }
            });
        }

        #[unsafe(method(putBack:))]
        fn put_back_action(&self, _s: Option<&AnyObject>) {
            self.put_back_selection();
        }

        #[unsafe(method(moveToFolder:))]
        fn move_to_folder_action(&self, _s: Option<&AnyObject>) {
            self.move_selection_to_folder();
        }

        #[unsafe(method(undo:))]
        fn undo_action(&self, _s: Option<&AnyObject>) {
            self.undo_last();
        }

        #[unsafe(method(goToFolder:))]
        fn go_to_folder(&self, _s: Option<&AnyObject>) {
            self.ask_go_to_folder();
        }

        #[unsafe(method(openSelection:))]
        fn open_selection(&self, _s: Option<&AnyObject>) {
            let sel = self.selection();
            self.open_paths(&sel);
        }

        #[unsafe(method(toggleHiddenFiles:))]
        fn toggle_hidden_action(&self, _s: Option<&AnyObject>) {
            self.toggle_hidden();
        }

        #[unsafe(method(splitResized:))]
        fn split_resized_note(&self, _n: &NSNotification) {
            self.split_resized();
        }

        #[unsafe(method(togglePreviewPane:))]
        fn toggle_preview_pane_action(&self, _s: Option<&AnyObject>) {
            self.toggle_preview_pane();
        }

        #[unsafe(method(openInViewer:))]
        fn open_in_viewer_action(&self, _s: Option<&AnyObject>) {
            for p in self.selection() {
                self.view_in_viewer(&resolve_alias(&p));
            }
        }

        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, item: &NSMenuItem) -> bool {
            self.validate_item(item)
        }
    }
);

impl BrowserWindowController {
    /// Enable/disable and check menu items for this window.
    fn validate_item(&self, item: &NSMenuItem) -> bool {
        let st = self.ivars().state.borrow();
        let action = item.action();
        let check = |on: bool| item.setState(if on { 1 } else { 0 });
        match action {
            a if a == Some(sel!(showInEnclosingFolder:)) => {
                drop(st);
                self.is_searching() && !self.selection().is_empty()
            }
            a if a == Some(sel!(goBack:)) => st.can_back(),
            a if a == Some(sel!(goForward:)) => st.can_forward(),
            a if a == Some(sel!(goEnclosing:)) => st.enclosing().is_some(),
            a if a == Some(sel!(goICloud:)) => home().join("Library/Mobile Documents/com~apple~CloudDocs").is_dir(),
            a if a == Some(sel!(viewAsIcons:)) => {
                check(st.view == ViewMode::Icon);
                true
            }
            a if a == Some(sel!(viewAsList:)) => {
                check(st.view == ViewMode::List);
                true
            }
            a if a == Some(sel!(viewAsGallery:)) => {
                check(st.view == ViewMode::Gallery);
                true
            }
            a if a == Some(sel!(copy:)) => {
                drop(st);
                !self.selection().is_empty()
            }
            a if a == Some(sel!(paste:)) || a == Some(sel!(moveItemHere:)) => {
                !super::dragdrop::pasteboard_paths(&objc2_app_kit::NSPasteboard::generalPasteboard()).is_empty()
            }
            a if a == Some(sel!(undo:)) => super::ops_queue::can_undo(),
            a if a == Some(sel!(cut:)) => false, // Finder doesn't cut files either
            a if [sel!(putBack:), sel!(moveToFolder:)].iter().any(|x| a == Some(*x)) => {
                drop(st);
                self.showing_trash() && !self.selection().is_empty()
            }
            a if [sel!(moveToTrash:), sel!(duplicateSelection:), sel!(makeAlias:), sel!(compressSelection:),
                  sel!(copyPath:), sel!(shareSelection:), sel!(quickLook:), sel!(openSelection:)]
                .iter().any(|x| a == Some(*x)) => {
                drop(st);
                !self.selection().is_empty() && !self.editing_text()
            }
            a if a == Some(sel!(renameSelection:)) => {
                drop(st);
                self.selection().len() == 1 && !self.editing_text()
            }
            a if a == Some(sel!(togglePreviewPane:)) => {
                check(self.ivars().show_preview.get());
                st.view != ViewMode::Gallery // the gallery has its own preview
            }
            a if a == Some(sel!(openInViewer:)) => {
                drop(st);
                let sel = self.selection();
                !sel.is_empty() && !self.editing_text() && sel.iter().all(|p| can_view(p))
            }
            a if a == Some(sel!(toggleHiddenFiles:)) => {
                item.setTitle(&ns(if st.show_hidden { "Hide Hidden Files" } else { "Show Hidden Files" }));
                true
            }
            _ => true,
        }
    }
}

impl BrowserWindowController {
    pub fn new(mtm: MainThreadMarker, location: PathBuf, autosave_frame: bool) -> Retained<Self> {
        let ivars = WindowIvars {
            state: RefCell::new({
                let mut st = BrowserState::new(location);
                st.show_hidden = prefs::load_hidden();
                st
            }),
            window: OnceCell::new(),
            split: OnceCell::new(),
            inner: OnceCell::new(),
            pane_motion: RefCell::new(crate::model::PaneMotion::default()),
            pane_sized: Cell::new(false),
            trash_bar: OnceCell::new(),
            content: OnceCell::new(),
            placeholder: OnceCell::new(),
            sidebar: OnceCell::new(),
            list: OnceCell::new(),
            icon: OnceCell::new(),
            gallery: OnceCell::new(),
            preview: OnceCell::new(),
            preview_item: OnceCell::new(),
            show_preview: Cell::new(prefs::load_show_preview()),
            pathbar: OnceCell::new(),
            toolbar: OnceCell::new(),
            shown_count: Cell::new(0),
            watcher: RefCell::new(None),
            trash_watchers: RefCell::new(Vec::new()),
            first_listing_epoch: Cell::new(0.0),
            last_put_back: RefCell::new(String::new()),
            last_filter_ms: Cell::new(0.0),
            context_menu: OnceCell::new(),
            ql_source: OnceCell::new(),
            installed: Cell::new(None),
            generation: std::cell::Cell::new(0),
            entries: RefCell::new(std::sync::Arc::new(Vec::new())),
            after_load: RefCell::new(None),
            positions: RefCell::new(std::collections::HashMap::new()),
            restore_position: Cell::new(false),
            filter: RefCell::new(String::new()),
            search_bar: OnceCell::new(),
            search: RefCell::new(None),
            search_gen: Cell::new(0),
            search_t0: Cell::new(None),
            last_search_ui_ms: Cell::new(0.0),
        };
        let this = Self::alloc(mtm).set_ivars(ivars);
        // SAFETY: NSObject's init has this signature.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.build(autosave_frame);
        this
    }

    fn build(&self, autosave_frame: bool) {
        let mtm = self.mtm();
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable
            | NSWindowStyleMask::FullSizeContentView;
        // SAFETY: standard window creation; released-when-closed is turned off below.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(920.0, 560.0)),
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: the controller owns the window; AppKit must not release it on close.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setMinSize(NSSize::new(480.0, 300.0));
        window.setDelegate(Some(ProtocolObject::from_ref(self)));

        // Sidebar | main split, sidebar in source-list style (filled in by Task 7).
        let split = super::split::GrabSplitController::new(mtm);
        let weak = Weak::from_retained(&self.retain());
        let weak2 = weak.clone();
        let sidebar = SidebarController::new(
            mtm,
            Box::new(move |item| {
                if let Some(me) = weak.load() {
                    me.sidebar_selected(item);
                }
            }),
            Box::new(move |paths, dest, allowed, perform| {
                let Some(me) = weak2.load() else {
                    return objc2_app_kit::NSDragOperation::None;
                };
                me.handle_drop(
                    paths,
                    Some(dest),
                    allowed,
                    perform,
                    super::dragdrop::current_modifiers(),
                )
            }),
        );
        let sidebar_vc = NSViewController::new(mtm);
        sidebar_vc.setView(&sidebar.make_view());
        let weak3 = Weak::from_retained(&self.retain());
        sidebar.set_on_trash_drop(Box::new(move |paths, perform| match weak3.load() {
            Some(me) => me.handle_trash_drop(paths, perform),
            None => objc2_app_kit::NSDragOperation::None,
        }));
        let _ = self.ivars().sidebar.set(sidebar);
        let sidebar_item = NSSplitViewItem::sidebarWithViewController(&sidebar_vc);
        sidebar_item.setMinimumThickness(150.0);
        sidebar_item.setMaximumThickness(320.0);
        split.addSplitViewItem(&sidebar_item);

        // The main area: content | preview pane, laid out below the toolbar (its safe area),
        // so the toolbar band is one protected strip across the window, as in Finder. Only the
        // sidebar runs up under the titlebar.
        let main_vc = NSViewController::new(mtm);
        let main = NSView::new(mtm);
        main_vc.setView(&main);
        let inner = super::split::GrabSplitController::new(mtm);
        let content_vc = NSViewController::new(mtm);
        let content = NSView::new(mtm);
        content_vc.setView(&content);
        let content_item = NSSplitViewItem::splitViewItemWithViewController(&content_vc);
        content_item.setMinimumThickness(280.0);
        inner.addSplitViewItem(&content_item);
        self.add_preview_pane(&inner);
        main_vc.addChildViewController(&inner);
        let inner_view = inner.view();
        inner_view.setTranslatesAutoresizingMaskIntoConstraints(false);
        main.addSubview(&inner_view);
        objc2_app_kit::NSLayoutConstraint::activateConstraints(
            &objc2_foundation::NSArray::from_retained_slice(&[
                inner_view
                    .topAnchor()
                    .constraintEqualToAnchor(&main.safeAreaLayoutGuide().topAnchor()),
                inner_view
                    .leadingAnchor()
                    .constraintEqualToAnchor(&main.leadingAnchor()),
                inner_view
                    .trailingAnchor()
                    .constraintEqualToAnchor(&main.trailingAnchor()),
                inner_view
                    .bottomAnchor()
                    .constraintEqualToAnchor(&main.bottomAnchor()),
            ]),
        );
        let main_item = NSSplitViewItem::splitViewItemWithViewController(&main_vc);
        split.addSplitViewItem(&main_item);
        window.setContentViewController(Some(&split));
        let toolbar = super::toolbar::make_toolbar(mtm);
        toolbar.setDelegate(Some(ProtocolObject::from_ref(self)));
        window.setToolbar(Some(&toolbar));
        window.setToolbarStyle(objc2_app_kit::NSWindowToolbarStyle::Unified);
        let _ = self.ivars().toolbar.set(toolbar);

        let list = ListController::new(mtm, self.content_callbacks());
        let menu = objc2_app_kit::NSMenu::new(mtm);
        menu.setDelegate(Some(ProtocolObject::from_ref(self)));
        let _ = self.ivars().context_menu.set(menu);
        let _ = self
            .ivars()
            .ql_source
            .set(super::quicklook::QuickLookSource::new(mtm));
        // Empty / permission message, centered over the content.
        let label = NSTextField::labelWithString(&ns(""), mtm);
        label.setTextColor(Some(&objc2_app_kit::NSColor::secondaryLabelColor()));
        label.setAlignment(objc2_app_kit::NSTextAlignment::Center);
        label.setTranslatesAutoresizingMaskIntoConstraints(false);
        label.setHidden(true);
        content.addSubview(&label);
        objc2_app_kit::NSLayoutConstraint::activateConstraints(
            &objc2_foundation::NSArray::from_retained_slice(&[
                label
                    .centerXAnchor()
                    .constraintEqualToAnchor(&content.centerXAnchor()),
                label
                    .centerYAnchor()
                    .constraintEqualToAnchor(&content.centerYAnchor()),
            ]),
        );
        let _ = self.ivars().list.set(list);

        // Attaching the split view controller shrinks the window to its views' fitting size,
        // so set the real size afterwards (a saved frame, if any, is restored below).
        window.setContentSize(NSSize::new(980.0, 600.0));
        if autosave_frame && !super::util::background_mode() {
            window.center();
            window.setFrameAutosaveName(&ns("FerriteBrowser"));
        } else if let Some(front) = FerriteAppDelegate::shared(mtm).key_window_controller() {
            let tl = front.window().frame();
            let origin = NSPoint::new(tl.origin.x, tl.origin.y + tl.size.height);
            window.cascadeTopLeftFromPoint(window.cascadeTopLeftFromPoint(origin));
        } else {
            window.center();
        }

        let _ = self.ivars().window.set(window);
        let _ = self.ivars().split.set(split);
        let _ = self.ivars().inner.set(inner);
        let _ = self.ivars().content.set(content.clone());
        let _ = self.ivars().placeholder.set(label);
        let bar = PathBar::new(mtm, self);
        bar.menu().setDelegate(Some(ProtocolObject::from_ref(self)));
        bar.view.setTranslatesAutoresizingMaskIntoConstraints(false);
        content.addSubview(&bar.view);
        objc2_app_kit::NSLayoutConstraint::activateConstraints(
            &objc2_foundation::NSArray::from_retained_slice(&[
                bar.view
                    .leadingAnchor()
                    .constraintEqualToAnchor(&content.leadingAnchor()),
                bar.view
                    .trailingAnchor()
                    .constraintEqualToAnchor(&content.trailingAnchor()),
                bar.view
                    .bottomAnchor()
                    .constraintEqualToAnchor(&content.bottomAnchor()),
            ]),
        );
        let _ = self.ivars().pathbar.set(bar);
        self.watch_trash_dirs();
        // Trash bar (only while the Trash is shown), then the search bar, then the view.
        let tbar = super::search_bar::TrashBar::new(mtm, self);
        tbar.view.setTranslatesAutoresizingMaskIntoConstraints(false);
        content.addSubview(&tbar.view);
        let sbar = super::search_bar::SearchBar::new(mtm, self);
        sbar.view
            .setTranslatesAutoresizingMaskIntoConstraints(false);
        content.addSubview(&sbar.view);
        objc2_app_kit::NSLayoutConstraint::activateConstraints(
            &objc2_foundation::NSArray::from_retained_slice(&[
                tbar.view
                    .leadingAnchor()
                    .constraintEqualToAnchor(&content.leadingAnchor()),
                tbar.view
                    .trailingAnchor()
                    .constraintEqualToAnchor(&content.trailingAnchor()),
                tbar.view
                    .topAnchor()
                    .constraintEqualToAnchor(&content.safeAreaLayoutGuide().topAnchor()),
                sbar.view
                    .leadingAnchor()
                    .constraintEqualToAnchor(&content.leadingAnchor()),
                sbar.view
                    .trailingAnchor()
                    .constraintEqualToAnchor(&content.trailingAnchor()),
                sbar.view
                    .topAnchor()
                    .constraintEqualToAnchor(&tbar.view.bottomAnchor()),
            ]),
        );
        let _ = self.ivars().trash_bar.set(tbar);
        let _ = self.ivars().search_bar.set(sbar);
        if let Some(split) = self.ivars().inner.get() {
            // SAFETY: splitResized: exists on self; removed in windowWillClose.
            unsafe {
                objc2_foundation::NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                    self,
                    sel!(splitResized:),
                    Some(objc2_app_kit::NSSplitViewDidResizeSubviewsNotification),
                    Some(&split.splitView()),
                )
            };
        }
        let nc = objc2_app_kit::NSWorkspace::sharedWorkspace().notificationCenter();
        // SAFETY: volumeDidUnmount: exists on self; removed in windowWillClose.
        unsafe {
            nc.addObserver_selector_name_object(
                self,
                sel!(volumeDidUnmount:),
                Some(objc2_app_kit::NSWorkspaceDidUnmountNotification),
                None,
            )
        };
        self.did_change_location();
        if let Some(l) = self.ivars().list.get() {
            l.focus();
        }
    }

    pub fn window(&self) -> &NSWindow {
        self.ivars().window.get().expect("built")
    }

    pub fn show(&self) {
        if super::util::background_mode() {
            self.window().orderBack(None);
        } else {
            self.window().makeKeyAndOrderFront(None);
        }
    }

    pub fn location(&self) -> PathBuf {
        self.ivars().state.borrow().location.clone()
    }

    pub fn navigate(&self, to: PathBuf) {
        if !to.is_dir() {
            self.ivars().restore_position.set(false);
            return;
        }
        self.remember_position();
        self.ivars().state.borrow_mut().navigate(to);
        self.did_change_location();
    }

    /// The shown folder vanished (deleted, renamed away, ejected): go to the nearest survivor.
    pub fn relocate_to_survivor(&self) {
        let here = self.location();
        let to = nearest_existing_ancestor(&here, &home());
        self.ivars().state.borrow_mut().relocate(to);
        self.did_change_location();
    }

    pub fn set_view(&self, v: ViewMode) {
        self.ivars().state.borrow_mut().view = v;
        self.install_view(v);
        self.save_prefs();
        self.sync_chrome();
        self.sync_preview_pane();
    }

    /// The preview pane: a collapsible split item after the content. It starts collapsed and
    /// opens when a file is selected (see `model::pane_wanted`).
    fn add_preview_pane(&self, split: &NSSplitViewController) {
        let mtm = self.mtm();
        let weak = Weak::from_retained(&self.retain());
        let weak_view = weak.clone();
        let pane = PreviewPane::new(
            mtm,
            // View in Ferrite Viewer, stepping through the folder in this window's sort.
            Box::new(move |p| {
                if let Some(me) = weak_view.load() {
                    me.view_in_viewer(&p);
                }
            }),
            Box::new(move |p| {
                if let Some(me) = weak.load() {
                    me.open_paths(&[p]);
                }
            }),
        );
        let vc = NSViewController::new(mtm);
        vc.setView(&pane.view());
        let item = NSSplitViewItem::splitViewItemWithViewController(&vc);
        item.setCanCollapse(true);
        item.setMinimumThickness(PANE_MIN);
        item.setMaximumThickness(PANE_MAX);
        // Window resizes go to the content, not the pane.
        item.setHoldingPriority(260.0);
        item.setCollapsed(true);
        split.addSplitViewItem(&item);
        let _ = self.ivars().preview.set(pane);
        let _ = self.ivars().preview_item.set(item);
    }

    /// The pane is open (expanded, or opening).
    fn preview_visible(&self) -> bool {
        self.ivars()
            .preview_item
            .get()
            .is_some_and(|i| !i.isCollapsed())
    }

    /// View ▸ Show Preview (⇧⌘P): per window, and the default for new windows.
    pub fn toggle_preview_pane(&self) {
        let on = !self.ivars().show_preview.get();
        self.ivars().show_preview.set(on);
        prefs::save_show_preview(on);
        self.sync_preview_pane();
    }

    /// Open or close the pane to match the feature, the view and the selection; a closed pane
    /// holds no preview. Opening shows the selection at once.
    fn sync_preview_pane(&self) {
        let Some(pane) = self.ivars().preview.get() else {
            return;
        };
        let sel = self.selection();
        let open = self.preview_visible();
        // Folders don't open the pane. A closed pane never opens for a multi-selection, so
        // only stat when the answer can matter, and stop counting at 2.
        let files = if sel.len() > 1 && !open {
            0
        } else {
            sel.iter()
                .filter(|p| !std::fs::metadata(p).is_ok_and(|m| m.is_dir()))
                .take(2)
                .count()
        };
        let want = crate::model::pane_wanted(
            self.ivars().show_preview.get(),
            self.ivars().state.borrow().view == ViewMode::Gallery,
            files,
            open,
        );
        if want != open {
            self.set_pane_open(want);
        }
        if want {
            pane.show(&sel);
        } else {
            pane.clear();
        }
    }

    /// After a listing refresh: an open pane re-checks the file it shows (it may have changed
    /// or gone); then open or close it for the selection as it is now.
    fn refresh_preview(&self) {
        let sel = self.selection();
        if self.preview_visible()
            && !sel.is_empty()
            && let Some(pane) = self.ivars().preview.get()
        {
            pane.refresh(&sel);
            return;
        }
        self.sync_preview_pane();
    }

    /// Expand (at the user's last width) or collapse the pane, animated briefly on screen.
    fn set_pane_open(&self, open: bool) {
        let Some(item) = self.ivars().preview_item.get() else {
            return;
        };
        let first_open = open && !self.ivars().pane_sized.replace(true);
        // This open/close supersedes any still running: only its own end re-enables saving.
        let generation = self.ivars().pane_motion.borrow_mut().begin();
        if super::util::background_mode() || !self.window().isVisible() || first_open {
            // Snap: test runs, windows not yet on screen, and the first open (the item has no
            // width of its own to animate to yet). The expansion itself resizes the
            // pane (to its minimum) before the user's width is applied: not a user resize.
            item.setCollapsed(!open);
            if open {
                self.apply_pane_width();
                // The split view controller finishes expanding in its next layout pass, at the
                // item's own last width (its minimum the first time): apply the user's after it.
                let weak = dispatch2::MainThreadBound::new(Weak::from_retained(&self.retain()), self.mtm());
                dispatch2::DispatchQueue::main().exec_async(move || {
                    let mtm = MainThreadMarker::new().expect("main");
                    if let Some(me) = weak.into_inner(mtm).load() {
                        me.apply_pane_width();
                        me.ivars().pane_motion.borrow_mut().end(generation);
                    }
                });
            } else {
                self.ivars().pane_motion.borrow_mut().end(generation);
            }
            return;
        }
        let weak = Weak::from_retained(&self.retain());
        let item2 = item.clone();
        let changes = block2::RcBlock::new(move |ctx: std::ptr::NonNull<objc2_app_kit::NSAnimationContext>| {
            // SAFETY: AppKit passes the current animation context.
            unsafe { ctx.as_ref() }.setDuration(PANE_ANIMATION_S);
            // SAFETY: NSSplitViewItem's animator proxy takes setCollapsed:.
            let proxy: Retained<NSSplitViewItem> = unsafe { msg_send![&*item2, animator] };
            proxy.setCollapsed(!open);
        });
        let done = block2::RcBlock::new(move || {
            if let Some(me) = weak.load() {
                // A superseded animation's end changes nothing.
                let current = me.ivars().pane_motion.borrow().moving();
                me.ivars().pane_motion.borrow_mut().end(generation);
                if current && !me.ivars().pane_motion.borrow().moving() && open {
                    me.apply_pane_width();
                }
            }
        });
        objc2_app_kit::NSAnimationContext::runAnimationGroup_completionHandler(&changes, Some(&done));
    }

    /// The selection changed (or the listing was refreshed): status bar, Quick Look, pane.
    fn selection_did_change(&self) {
        self.update_status();
        if let Some(src) = self.ivars().ql_source.get() {
            super::quicklook::refresh(self.mtm(), src, &self.selection());
        }
        self.sync_preview_pane();
    }

    /// Give the open pane the width the user last left it (300 pt the first time).
    fn apply_pane_width(&self) {
        let Some(split) = self.ivars().inner.get() else { return };
        if !self.preview_visible() {
            return;
        }
        // Lay out the whole window first: the split sits inside the main area's safe area, and
        // an item just expanded only gets its frame in a full pass.
        if let Some(v) = self.window().contentView() {
            v.layoutSubtreeIfNeeded();
        }
        let sv = split.splitView();
        let w = prefs::load_preview_width();
        let pos = sv.frame().size.width - w - sv.dividerThickness();
        sv.setPosition_ofDividerAtIndex(pos, 0);
        sv.layoutSubtreeIfNeeded();
    }

    /// The user dragged the pane's divider: remember the width for new windows and the next
    /// time the pane opens.
    fn split_resized(&self) {
        // Not while it opens or closes, and not while the window is resized (the content's
        // minimum can squeeze the pane): only the user's own divider drags count.
        if !self.preview_visible()
            || self.ivars().pane_motion.borrow().moving()
            || self.window().inLiveResize()
        {
            return;
        }
        if let Some(pane) = self.ivars().preview.get() {
            let w = pane.view().frame().size.width;
            if (PANE_MIN..=PANE_MAX).contains(&w) {
                prefs::save_preview_width(w);
            }
        }
    }

    pub fn test_trash_bar(&self) -> Option<&super::search_bar::TrashBar> {
        self.ivars().trash_bar.get()
    }

    pub fn test_set_pane_width(&self, w: f64) {
        if let Some(split) = self.ivars().inner.get() {
            let sv = split.splitView();
            let pos = sv.frame().size.width - w - sv.dividerThickness();
            sv.setPosition_ofDividerAtIndex(pos, 0);
            sv.layoutSubtreeIfNeeded();
        }
    }

    /// Test driver: where things sit, in window coordinates (y up): the toolbar's bottom edge
    /// (top of the content layout rect), the top of the content | pane split and of the pane,
    /// the sidebar's top and the window's content height, the pane's width and whether it is
    /// collapsed, and the drag-zone widths of the sidebar and pane dividers.
    pub fn test_layout_json(&self) -> String {
        let win = self.window();
        if let Some(c) = win.contentView() {
            c.layoutSubtreeIfNeeded();
        }
        let top_of = |v: &NSView| {
            let r = v.convertRect_toView(v.bounds(), None);
            r.origin.y + r.size.height
        };
        let toolbar_bottom = {
            let r = win.contentLayoutRect();
            r.origin.y + r.size.height
        };
        let inner = self.ivars().inner.get().expect("built");
        let split = self.ivars().split.get().expect("built");
        let pane = self.ivars().preview.get().expect("built").view();
        let sidebar_top = split
            .splitViewItems()
            .firstObject()
            .map(|i| top_of(&i.viewController(self.mtm()).view()))
            .unwrap_or(-1.0);
        let window_top = win.contentView().map(|v| v.frame().size.height).unwrap_or(-1.0);
        format!(
            "\"toolbar_bottom\":{toolbar_bottom:.1},\"split_top\":{:.1},\"pane_top\":{:.1},\"sidebar_top\":{sidebar_top:.1},\"window_top\":{window_top:.1},\"pane_width\":{:.1},\"pane_collapsed\":{},\"sidebar_grab\":{:.1},\"pane_grab\":{:.1}",
            top_of(&inner.view()),
            top_of(&pane),
            if self.preview_visible() { pane.frame().size.width } else { 0.0 },
            !self.preview_visible(),
            split.test_grab_width(0),
            inner.test_grab_width(0),
        )
    }

    pub fn toggle_hidden(&self) {
        let now = {
            let mut st = self.ivars().state.borrow_mut();
            st.show_hidden = !st.show_hidden;
            st.show_hidden
        };
        prefs::save_hidden(now);
        self.sync_chrome();
        self.reload();
    }

    /// Reload when the folder changes; move to a surviving folder if it disappears.
    fn watch(&self, loc: &std::path::Path) {
        let weak = Weak::from_retained(&self.retain());
        let w = FolderWatcher::watch(
            loc,
            Box::new(move |change| {
                let Some(me) = weak.load() else { return };
                match change {
                    Change::Contents => me.reload(),
                    Change::RootGone => {
                        if me.location().is_dir() {
                            me.reload(); // e.g. renamed back, or a parent changed
                        } else {
                            me.relocate_to_survivor();
                        }
                    }
                }
            }),
        );
        *self.ivars().watcher.borrow_mut() = w;
    }

    /// Refresh the Trash view and the sidebar's Trash icon when any Trash folder changes.
    fn watch_trash_dirs(&self) {
        let Ok(dirs) = super::disk_tools::trash_dirs() else { return };
        let watchers = dirs
            .iter()
            .filter_map(|d| {
                let weak = Weak::from_retained(&self.retain());
                FolderWatcher::watch(
                    d,
                    Box::new(move |_| {
                        if let Some(me) = weak.load() {
                            me.trash_changed();
                        }
                    }),
                )
            })
            .collect();
        *self.ivars().trash_watchers.borrow_mut() = watchers;
    }

    /// A volume was unmounted: leave it if this window is showing something on it.
    fn volume_unmounted(&self, n: &NSNotification) {
        let path = n
            .userInfo()
            .and_then(|ui| ui.objectForKey(&ns("NSWorkspaceVolumeURLKey")))
            .and_then(|o| o.downcast::<objc2_foundation::NSURL>().ok())
            .and_then(|u| super::util::url_path(&u));
        let Some(vol) = path else { return };
        // Results from the ejected disk can't be opened any more: drop them.
        let dropped = if let Some(s) = self.ivars().search.borrow_mut().as_mut() {
            let kept: Vec<fs_core::Entry> = s
                .results
                .iter()
                .filter(|e| !e.path.starts_with(&vol))
                .cloned()
                .collect();
            let changed = kept.len() != s.results.len();
            s.results = std::sync::Arc::new(kept);
            changed
        } else {
            false
        };
        if dropped {
            let hidden = self.ivars().state.borrow().show_hidden;
            self.apply_filter(hidden);
        }
        if self.location().starts_with(&vol) {
            self.relocate_to_survivor();
        }
    }

    fn history_step(&self, forward: bool) {
        self.remember_position();
        self.ivars().restore_position.set(true);
        let moved = {
            let mut st = self.ivars().state.borrow_mut();
            if forward {
                st.forward().is_some()
            } else {
                st.back().is_some()
            }
        };
        if moved {
            self.did_change_location();
        } else {
            self.ivars().restore_position.set(false);
        }
    }

    /// Note where the shown folder is scrolled and what is selected, before leaving it.
    fn remember_position(&self) {
        if self.is_searching() || self.showing_trash() {
            return; // what's on screen isn't the folder's own listing
        }
        let Some(v) = self.current_view() else { return };
        let Some(y) = v.scroll_offset() else { return };
        let mut m = self.ivars().positions.borrow_mut();
        if m.len() > 500 {
            m.clear();
        }
        m.insert(self.location(), (y, v.selection()));
    }

    /// Put a folder back as it was left (see `remember_position`), once its listing is shown.
    /// Skipped when something else already asked for a selection after the load.
    fn restore_remembered_position(&self, loc: &Path) {
        if !self.ivars().restore_position.replace(false) {
            return;
        }
        if self.ivars().after_load.borrow().is_some() {
            return;
        }
        let Some((y, selection)) = self.ivars().positions.borrow().get(loc).cloned() else {
            return;
        };
        let loc = loc.to_path_buf();
        *self.ivars().after_load.borrow_mut() = Some(Box::new(move |w: &Self| {
            if w.location() != loc {
                return;
            }
            let Some(v) = w.current_view() else { return };
            if !selection.is_empty() {
                v.select(&selection);
                w.selection_did_change();
            }
            v.set_scroll_offset(y);
        }));
    }

    fn sort_by_choice(&self, tag: isize) {
        let Some((_, key)) = super::toolbar::SORT_CHOICES.get(tag as usize) else {
            return;
        };
        // Dates and size read best newest/largest first, like Finder.
        let ascending = matches!(key, fs_core::SortKey::Name | fs_core::SortKey::Kind);
        self.ivars().state.borrow_mut().sort = (*key, ascending);
        self.save_prefs();
        self.reload();
    }

    fn follow_path_click(&self, sender: &objc2_app_kit::NSPathControl) {
        let url = sender.clickedPathItem().and_then(|i| i.URL());
        if let Some(p) = url.and_then(|u| super::util::url_path(&u)) {
            self.navigate(p);
        }
    }

    /// Store this folder's view settings (and make them the default for unvisited folders).
    fn save_prefs(&self) {
        let st = self.ivars().state.borrow();
        let p = crate::model::WindowPrefs {
            view: st.view,
            show_hidden: st.show_hidden,
            sort_key: st.sort.0,
            ascending: st.sort.1,
            icon_size: st.icon_size,
        };
        prefs::save_for(&st.location, &p);
    }

    /// Apply remembered view settings for the current folder (hidden files stay per window).
    fn load_prefs(&self) {
        let loc = self.location();
        let p = prefs::load_for(&loc);
        let mut st = self.ivars().state.borrow_mut();
        st.view = p.view;
        st.sort = (p.sort_key, p.ascending);
        st.icon_size = p.icon_size;
        drop(st);
        if let Some(i) = self.ivars().icon.get() {
            i.set_icon_size(p.icon_size as f64);
        }
    }

    /// Toolbar, path bar and status reflect the current state.
    fn sync_chrome(&self) {
        let st = self.ivars().state.borrow();
        if let Some(tb) = self.ivars().toolbar.get() {
            super::toolbar::sync(tb, st.can_back(), st.can_forward(), st.view, st.show_hidden);
        }
        let loc = st.location.clone();
        drop(st);
        if let Some(bar) = self.ivars().pathbar.get() {
            bar.set_location(&loc);
        }
        self.update_status();
    }

    pub fn update_status(&self) {
        if let Some(bar) = self.ivars().pathbar.get() {
            let selected = self.selection().len();
            bar.set_status(self.ivars().shown_count.get(), selected, &self.location());
            let (fraction, indexing) = super::index_service::progress();
            if !indexing.is_empty() {
                bar.append_status(&indexing);
            }
            bar.set_progress(fraction);
        }
    }

    /// Settings changed what the sidebar shows, or the shown folders' defaults.
    pub fn apply_settings(&self) {
        if let Some(sb) = self.ivars().sidebar.get() {
            sb.apply_show();
        }
    }

    // ----- hooks for the background test driver -----

    /// The bottom bar's text and progress bar value (None while hidden).
    pub fn test_status_bar(&self) -> (String, Option<f64>) {
        self.ivars()
            .pathbar
            .get()
            .map(|b| (b.status_text(), b.progress_value()))
            .unwrap_or_default()
    }

    pub fn test_set_search(&self, text: &str) {
        self.set_filter(text.to_string());
    }
    pub fn test_sort_state(&self) -> (fs_core::SortKey, bool) {
        self.ivars().state.borrow().sort
    }
    pub fn test_sort(&self, key: fs_core::SortKey, ascending: bool) {
        self.ivars().state.borrow_mut().sort = (key, ascending);
        self.reload();
    }
    pub fn test_icon_size(&self, s: f64) {
        if let Some(i) = self.ivars().icon.get() {
            i.set_icon_size(s);
        }
    }
    pub fn test_drop(
        &self,
        paths: Vec<PathBuf>,
        dest: Option<PathBuf>,
        mods: fs_core::Modifiers,
    ) -> String {
        let op = self.handle_drop(
            paths,
            dest,
            objc2_app_kit::NSDragOperation::Every,
            true,
            mods,
        );
        format!("{op:?}")
    }
    /// Drop files on the sidebar's Trash row; the operation shown.
    pub fn test_trash_drop(&self, paths: Vec<PathBuf>) -> String {
        let hover = self.handle_trash_drop(paths.clone(), false);
        let op = self.handle_trash_drop(paths, true);
        format!("{hover:?}/{op:?}")
    }
    /// The content view's scroll offset.
    pub fn test_scroll_offset(&self) -> f64 {
        self.current_view().and_then(|v| v.scroll_offset()).unwrap_or(-1.0)
    }
    pub fn test_set_scroll_offset(&self, y: f64) {
        if let Some(v) = self.current_view() {
            v.set_scroll_offset(y);
        }
    }
    /// Titles of the path bar's right-click menu.
    pub fn test_path_menu(&self) -> Vec<String> {
        let Some(bar) = self.ivars().pathbar.get() else { return Vec::new() };
        let menu = bar.menu();
        menu.removeAllItems();
        super::context_menu::fill_path_bar_menu(self.mtm(), menu);
        menu.itemArray().iter().map(|i| i.title().to_string()).collect()
    }
    pub fn test_tag(&self, i: isize) {
        self.toggle_tag_index(i);
    }
    pub fn test_rename(&self, old: &std::path::Path, new_name: &str) {
        self.do_rename(old, new_name);
    }
    pub fn test_open(&self, paths: &[PathBuf]) {
        self.open_paths(paths);
    }
    /// Double-click the selection (the content views' open callback).
    pub fn test_double_click(&self) {
        (self.content_callbacks().open)(self.selection());
    }
    /// Titles of the context menu as it would appear for a click on the selection (or empty space).
    pub fn test_context_menu(&self, on_item: bool) -> Vec<String> {
        let mtm = self.mtm();
        let menu = objc2_app_kit::NSMenu::new(mtm);
        let sel = self.selection();
        if on_item && !sel.is_empty() {
            super::context_menu::fill_item_menu(mtm, &menu, &sel, self, self.showing_trash(), self.favorite_state(&sel));
        } else if self.showing_trash() {
            super::context_menu::fill_trash_background_menu(mtm, &menu);
        } else {
            super::context_menu::fill_background_menu(mtm, &menu, false, false);
        }
        let mut out = Vec::new();
        for i in menu.itemArray().iter() {
            if i.isSeparatorItem() {
                out.push("—".to_string());
                continue;
            }
            out.push(i.title().to_string());
            // The Tags submenu: one line per color, noting a colored (non-template) dot.
            if let Some(sub) = i.submenu().filter(|_| i.title().to_string() == "Tags") {
                for s in sub.itemArray().iter() {
                    let dot = s.image().is_some_and(|img| !img.isTemplate());
                    let mark = if dot { " (color dot)" } else { "" };
                    out.push(format!("Tags > {}{mark}", s.title()));
                }
            }
        }
        out
    }
    /// Would the menu item for `action` be enabled right now?
    pub fn test_validate(&self, action: objc2::runtime::Sel) -> bool {
        // SAFETY: plain menu item construction.
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(self.mtm()),
                &ns("t"),
                Some(action),
                &ns(""),
            )
        };
        self.validate_item(&item)
    }
    pub fn test_select_all(&self) {
        let all: Vec<PathBuf> = self
            .ivars()
            .entries
            .borrow()
            .iter()
            .map(|e| e.path.clone())
            .collect();
        if let Some(v) = self.current_view() {
            v.select(&all);
        }
    }
    /// Re-show the current listing synchronously (what every reload does on the main thread).
    pub fn test_reshow(&self) {
        let hidden = self.ivars().state.borrow().show_hidden;
        self.apply_filter(hidden);
    }
    /// Open the Go to Folder sheet (to check what's enabled behind a sheet).
    pub fn test_open_sheet(&self) {
        self.ask_go_to_folder();
    }
    pub fn test_copy_selection(&self) {
        self.copy_selection();
    }
    pub fn test_list(&self) -> Option<&ListController> {
        self.ivars().list.get().map(|l| &**l)
    }
    pub fn test_select(&self, paths: &[PathBuf]) {
        if let Some(v) = self.current_view() {
            v.select(paths);
        }
        self.selection_did_change(); // programmatic selection doesn't fire the views' delegates
    }
    pub fn test_preview(&self) -> Option<&PreviewPane> {
        self.ivars().preview.get().map(|p| &**p)
    }
    pub fn test_gallery_renderer(&self) -> String {
        self.ivars().gallery.get().map(|g| g.test_renderer()).unwrap_or_default()
    }
    pub fn test_preview_pane(&self, on: bool) {
        if self.ivars().show_preview.get() != on {
            self.toggle_preview_pane();
        }
    }
    pub fn test_state(&self) -> super::testdriver::TestState {
        let st = self.ivars().state.borrow();
        let label = self.ivars().placeholder.get().expect("built");
        super::testdriver::TestState {
            title: self.window().title().to_string(),
            location: st.location.to_string_lossy().into_owned(),
            view: format!("{:?}", st.view),
            show_hidden: st.show_hidden,
            overlay: if label.isHidden() {
                String::new()
            } else {
                label.stringValue().to_string()
            },
            first_listing_epoch: self.ivars().first_listing_epoch.get(),
            filter_ms: self.ivars().last_filter_ms.get(),
            status: self
                .ivars()
                .pathbar
                .get()
                .map(|b| b.status_text())
                .unwrap_or_default(),
            rows: self
                .ivars()
                .list
                .get()
                .map(|l| l.row_names())
                .unwrap_or_default(),
            selection: drop_then(st, || self.selection())
                .iter()
                .map(|p| {
                    p.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                })
                .collect(),
        }
    }

    fn set_filter(&self, text: String) {
        *self.ivars().filter.borrow_mut() = text;
        let show_hidden = self.ivars().state.borrow().show_hidden;
        let t = std::time::Instant::now();
        self.apply_filter(show_hidden);
        self.ivars()
            .last_filter_ms
            .set(t.elapsed().as_secs_f64() * 1000.0);
    }

    fn did_change_location(&self) {
        self.leave_search_ui(); // browsing somewhere ends any search / Recents / tag list
        if let Some(p) = self.ivars().preview.get() {
            p.clear(); // whatever it showed belongs to the folder we left
        }
        self.load_prefs();
        let loc = self.location();
        prefs::save_last_folder(&loc);
        let w = self.window();
        w.setTitle(&ns(&display_name(&loc)));
        w.setRepresentedURL(Some(&file_url(&loc)));
        if let Some(sb) = self.ivars().sidebar.get() {
            sb.highlight(&loc);
        }
        self.sync_chrome();
        self.watch(&loc);
        self.restore_remembered_position(&loc);
        self.reload();
    }

    fn sidebar_selected(&self, item: SidebarItem) {
        // A favorite whose folder was moved or deleted: say so, rather than highlighting the
        // row and leaving the window on the old folder as if nothing was clicked.
        if let SidebarItem::Folder(p) = &item
            && !p.is_dir()
        {
            super::util::show_error(
                &format!("“{}” can’t be found", display_name(p)),
                &format!(
                    "{} was moved or deleted. Right-click it in the sidebar and choose Remove from Sidebar.",
                    p.display()
                ),
            );
            if let Some(sb) = self.ivars().sidebar.get() {
                sb.highlight(&self.location());
            }
            return;
        }
        match item {
            SidebarItem::Folder(p)
            | SidebarItem::ICloudDrive(p)
            | SidebarItem::Volume { path: p, .. }
            | SidebarItem::Cloud { path: p, .. } => self.navigate(p),
            SidebarItem::AirDrop => self.share_via_airdrop(),
            SidebarItem::Recents => self.show_special(Source::Recents),
            SidebarItem::Trash => self.show_special(Source::Trash),
            SidebarItem::Tag(t) => self.show_special(Source::Tag(t.name)),
            SidebarItem::SavedSearch(s) => self.run_saved_search(s),
            SidebarItem::Tool(k) => {
                super::tool_window::open(self.mtm(), k, self.location());
                // A tool opens its own window; keep the sidebar on the folder shown here.
                if let Some(sb) = self.ivars().sidebar.get() {
                    sb.highlight(&self.location());
                }
            }
        }
    }

    /// AirDrop the selection. Until the content views exist (Task 8+) there is no selection,
    /// so this explains how to use it.
    pub fn share_via_airdrop(&self) {
        let sel = self.selection();
        if sel.is_empty() {
            super::util::show_error(
                "Select files to AirDrop",
                "Select one or more items, then choose AirDrop.",
            );
            if let Some(sb) = self.ivars().sidebar.get() {
                sb.highlight(&self.location());
            }
            return;
        }
        super::share::airdrop(&sel);
    }

    /// Selected items in the current content view.
    pub fn selection(&self) -> Vec<PathBuf> {
        self.current_view()
            .map(|v| v.selection())
            .unwrap_or_default()
    }

    fn current_view(&self) -> Option<&dyn ContentView> {
        let mode = self.ivars().installed.get()?;
        match mode {
            ViewMode::Icon => self.ivars().icon.get().map(|v| &**v as &dyn ContentView),
            ViewMode::Gallery => self.ivars().gallery.get().map(|v| &**v as &dyn ContentView),
            ViewMode::List => self.ivars().list.get().map(|v| &**v as &dyn ContentView),
        }
    }

    /// Put the view for `mode` into the content area (creating it on first use).
    fn install_view(&self, mode: ViewMode) {
        if self.ivars().installed.get() == Some(mode) {
            return;
        }
        let mtm = self.mtm();
        let keep = self.selection();
        if self.ivars().installed.get() == Some(ViewMode::Gallery)
            && let Some(g) = self.ivars().gallery.get()
        {
            g.release_preview(); // its preview holds memory the other views don't need
        }
        let new_view: Retained<NSView> = match mode {
            ViewMode::Icon => {
                let icon = self.ivars().icon.get_or_init(|| {
                    let size = self.ivars().state.borrow().icon_size;
                    IconController::new(mtm, self.content_callbacks(), size)
                });
                let weak = Weak::from_retained(&self.retain());
                icon.on_icon_size(Box::new(move |s| {
                    if let Some(me) = weak.load() {
                        me.ivars().state.borrow_mut().icon_size = s;
                        me.save_prefs();
                    }
                }));
                icon.view()
            }
            ViewMode::Gallery => self
                .ivars()
                .gallery
                .get_or_init(|| GalleryView::new(mtm, self.content_callbacks()))
                .view(),
            ViewMode::List => self.ivars().list.get().expect("built").view(),
        };
        let content = self.content_host();
        for sub in content.subviews().iter() {
            // Keep the overlay label; swap the content view underneath it.
            let is_bar = self
                .ivars()
                .pathbar
                .get()
                .is_some_and(|b| std::ptr::eq::<NSView>(&*b.view, &*sub));
            let is_search_bar = self
                .ivars()
                .search_bar
                .get()
                .is_some_and(|b| std::ptr::eq::<NSView>(&**b.view, &*sub));
            let is_trash_bar = self
                .ivars()
                .trash_bar
                .get()
                .is_some_and(|b| std::ptr::eq::<NSView>(&**b.view, &*sub));
            if sub.downcast_ref::<NSTextField>().is_none() && !is_bar && !is_search_bar && !is_trash_bar {
                sub.removeFromSuperview();
            }
        }
        new_view.setTranslatesAutoresizingMaskIntoConstraints(false);
        let label = self.ivars().placeholder.get().expect("built");
        content.addSubview_positioned_relativeTo(
            &new_view,
            objc2_app_kit::NSWindowOrderingMode::Below,
            Some(label),
        );
        objc2_app_kit::NSLayoutConstraint::activateConstraints(
            &objc2_foundation::NSArray::from_retained_slice(&[
                new_view
                    .leadingAnchor()
                    .constraintEqualToAnchor(&content.leadingAnchor()),
                new_view
                    .trailingAnchor()
                    .constraintEqualToAnchor(&content.trailingAnchor()),
                new_view.topAnchor().constraintEqualToAnchor(
                    &self
                        .ivars()
                        .search_bar
                        .get()
                        .expect("built")
                        .view
                        .bottomAnchor(),
                ),
                new_view.bottomAnchor().constraintEqualToAnchor(
                    &self.ivars().pathbar.get().expect("built").view.topAnchor(),
                ),
            ]),
        );
        self.ivars().installed.set(Some(mode));
        if let (Some(v), Some(menu)) = (self.current_view(), self.ivars().context_menu.get()) {
            v.set_menu(menu);
        }
        // Show what we already have immediately; the reload that follows refreshes it.
        let show_hidden = self.ivars().state.borrow().show_hidden;
        self.apply_filter(show_hidden);
        if let Some(v) = self.current_view() {
            // Carry the selection over; with none, leave the view's own default (the gallery
            // picks the first item).
            if !keep.is_empty() {
                v.select(&keep);
            }
            v.focus();
        }
    }

    fn content_callbacks(&self) -> ContentCallbacks {
        let w1 = Weak::from_retained(&self.retain());
        let w2 = w1.clone();
        ContentCallbacks {
            open: Box::new(move |paths| {
                if let Some(me) = w1.load() {
                    me.activate_paths(&paths);
                }
            }),
            sort: Box::new(move |key, asc| {
                if let Some(me) = w2.load() {
                    me.ivars().state.borrow_mut().sort = (key, asc);
                    me.save_prefs();
                    me.reload();
                }
            }),
            rename: {
                let w5 = Weak::from_retained(&self.retain());
                Box::new(move |old, new_name| {
                    if let Some(me) = w5.load() {
                        me.do_rename(&old, &new_name);
                    }
                })
            },
            drop: {
                let w4 = Weak::from_retained(&self.retain());
                Box::new(move |paths, dest, allowed, perform| {
                    let Some(me) = w4.load() else {
                        return objc2_app_kit::NSDragOperation::None;
                    };
                    me.handle_drop(
                        paths,
                        dest,
                        allowed,
                        perform,
                        super::dragdrop::current_modifiers(),
                    )
                })
            },
            selection_changed: {
                let w3 = Weak::from_retained(&self.retain());
                Box::new(move || {
                    if let Some(me) = w3.load() {
                        me.selection_did_change();
                    }
                })
            },
        }
    }

    /// Go ▸ Go to Folder…: a sheet with a path field ("~" and "~/x" work).
    fn ask_go_to_folder(&self) {
        let mtm = self.mtm();
        let alert = objc2_app_kit::NSAlert::new(mtm);
        alert.setMessageText(&ns("Go to Folder"));
        alert.addButtonWithTitle(&ns("Go"));
        alert.addButtonWithTitle(&ns("Cancel"));
        let field = objc2_app_kit::NSTextField::textFieldWithString(
            &ns(&self.location().to_string_lossy()),
            mtm,
        );
        field.setFrame(NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(360.0, 24.0),
        ));
        alert.setAccessoryView(Some(&field));
        alert.window().setInitialFirstResponder(Some(&field));
        let weak = Weak::from_retained(&self.retain());
        let f2 = field.clone();
        let handler = block2::RcBlock::new(move |resp: objc2_app_kit::NSModalResponse| {
            if resp != objc2_app_kit::NSAlertFirstButtonReturn {
                return;
            }
            let Some(me) = weak.load() else { return };
            let raw = f2.stringValue().to_string();
            let path = expand_tilde(raw.trim());
            if path.is_dir() {
                me.navigate(path);
            } else if let Some(parent) = path.parent().filter(|p| p.is_dir()) {
                // A file path: show its folder, like Finder.
                me.navigate(parent.to_path_buf());
            } else {
                super::util::show_error("The folder can't be found.", &raw);
            }
        });
        alert.beginSheetModalForWindow_completionHandler(self.window(), Some(&handler));
    }

    /// A drag over (or dropped on) this window. `dest` None = the folder being shown.
    pub fn handle_drop(
        &self,
        paths: Vec<PathBuf>,
        dest: Option<PathBuf>,
        allowed: objc2_app_kit::NSDragOperation,
        perform: bool,
        mods: fs_core::Modifiers,
    ) -> objc2_app_kit::NSDragOperation {
        let dest = dest.unwrap_or_else(|| self.location());
        let dest = cloud_drive_destination(dest);
        let Some(op) = super::dragdrop::decide(&paths, &dest, mods, allowed) else {
            return objc2_app_kit::NSDragOperation::None;
        };
        if perform {
            super::ops_queue::submit(op, paths, dest);
        }
        super::dragdrop::to_drag_op(op)
    }

    /// True while a text field (search, inline rename) has keyboard focus — then Return and
    /// Space must type, not rename / Quick Look.
    fn editing_text(&self) -> bool {
        // A sheet (rename, Go to Folder) or another key window (Get Info) owns the keyboard.
        let w = self.window();
        if w.attachedSheet().is_some() {
            return true;
        }
        let app = objc2_app_kit::NSApplication::sharedApplication(self.mtm());
        // (The Quick Look panel doesn't count: Space must still close it.)
        if app.keyWindow().is_some_and(|k| {
            !std::ptr::eq(&*k, w)
                && k.downcast_ref::<objc2_quick_look_ui::QLPreviewPanel>()
                    .is_none()
        }) {
            return true;
        }
        self.window()
            .firstResponder()
            .is_some_and(|r| r.downcast_ref::<objc2_app_kit::NSTextView>().is_some())
    }

    fn fill_context_menu(&self, menu: &objc2_app_kit::NSMenu) {
        menu.removeAllItems();
        let mtm = self.mtm();
        let on_item = self.current_view().is_some_and(|v| v.context_click());
        let sel = self.selection();
        if on_item && !sel.is_empty() {
            super::context_menu::fill_item_menu(mtm, menu, &sel, self, self.showing_trash(), self.favorite_state(&sel));
        } else if self.showing_trash() {
            super::context_menu::fill_trash_background_menu(mtm, menu);
        } else {
            let can_paste = !super::dragdrop::pasteboard_paths(
                &objc2_app_kit::NSPasteboard::generalPasteboard(),
            )
            .is_empty();
            let hidden = self.ivars().state.borrow().show_hidden;
            super::context_menu::fill_background_menu(mtm, menu, hidden, can_paste);
        }
    }

    fn report(&self, what: &str, e: &fs_core::FsError) {
        super::util::show_error(what, &describe_error(e));
    }

    /// ⌘I: one Get Info window per selected item (or for the folder itself).
    fn show_info(&self) {
        let mut sel = self.selection();
        if sel.is_empty() {
            sel.push(self.location());
        }
        for p in sel {
            super::get_info::show(self.mtm(), &p);
        }
    }

    /// True while the window shows the Trash.
    pub fn showing_trash(&self) -> bool {
        self.ivars()
            .search
            .borrow()
            .as_ref()
            .is_some_and(|s| s.source == Source::Trash)
    }

    /// Something was trashed, put back or deleted: refresh the Trash list and the sidebar icon.
    pub fn trash_changed(&self) {
        if self.showing_trash() {
            self.ivars().search_gen.set(self.ivars().search_gen.get() + 1);
            self.run_search();
        }
        if let Some(sb) = self.ivars().sidebar.get() {
            sb.refresh();
            if !self.showing_trash() {
                sb.highlight(&self.location());
            }
        }
    }

    /// Put Back: only to a place Ferrite's history or Finder's record knows; otherwise say so
    /// (and offer Move To…) rather than guess.
    fn put_back_selection(&self) {
        let sel = self.selection();
        if sel.is_empty() {
            return;
        }
        let (done, unknown, failed) = super::disk_tools::put_back(&sel);
        self.ivars().last_put_back.replace(format!(
            "put back {} unknown {} failed {}",
            done.len(),
            unknown.len(),
            failed.len()
        ));
        self.trash_changed();
        if super::util::background_mode() {
            return;
        }
        if !failed.is_empty() {
            let lines: Vec<String> =
                failed.iter().map(|(p, e)| format!("“{}”: {e}", display_name(p))).collect();
            super::util::show_error("Some items couldn't be put back", &lines.join("\n"));
        }
        if !unknown.is_empty() {
            let names: Vec<String> = unknown.iter().take(5).map(|p| format!("“{}”", display_name(p))).collect();
            let alert = objc2_app_kit::NSAlert::new(self.mtm());
            alert.setMessageText(&ns("Ferrite doesn't know where these came from"));
            alert.setInformativeText(&ns(&format!(
                "{}{} were moved to the Trash by another app, so there's no record of their original folder. You can move them to a folder you choose.",
                names.join(", "),
                if unknown.len() > 5 { format!(" and {} more", unknown.len() - 5) } else { String::new() }
            )));
            alert.addButtonWithTitle(&ns("Move To…"));
            alert.addButtonWithTitle(&ns("Cancel"));
            if alert.runModal() == objc2_app_kit::NSAlertFirstButtonReturn {
                self.move_paths_to_folder(&unknown);
            }
        }
    }

    fn move_selection_to_folder(&self) {
        let sel = self.selection();
        if !sel.is_empty() {
            self.move_paths_to_folder(&sel);
        }
    }

    /// Ask for a folder (never in background runs) and move `paths` there, keeping both when a
    /// name is taken.
    fn move_paths_to_folder(&self, paths: &[PathBuf]) {
        if super::util::background_mode() {
            return;
        }
        let mtm = self.mtm();
        let panel = objc2_app_kit::NSOpenPanel::openPanel(mtm);
        panel.setCanChooseDirectories(true);
        panel.setCanChooseFiles(false);
        panel.setCanCreateDirectories(true);
        panel.setPrompt(Some(&ns("Move Here")));
        if panel.runModal() != objc2_app_kit::NSModalResponseOK {
            return;
        }
        let Some(dir) = panel.URL().and_then(|u| super::util::url_path(&u)) else { return };
        let mut failed = Vec::new();
        for p in paths {
            let Some(name) = p.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
            let to = dir.join(fs_core::unique_name(&dir, &name));
            if let Err(e) = std::fs::rename(p, &to) {
                failed.push(format!("“{name}”: {e}"));
            }
        }
        if !failed.is_empty() {
            super::util::show_error("Some items couldn't be moved", &failed.join("\n"));
        }
        self.trash_changed();
    }

    fn trash_selection(&self) {
        self.trash_paths(self.selection());
    }

    /// Dropping files on the sidebar's Trash row: move them to the Trash. Items already in a
    /// Trash folder are refused.
    fn handle_trash_drop(&self, paths: Vec<PathBuf>, perform: bool) -> objc2_app_kit::NSDragOperation {
        let in_trash = |p: &Path| p.components().any(|c| c.as_os_str() == ".Trash" || c.as_os_str() == ".Trashes");
        if paths.is_empty() || paths.iter().any(|p| in_trash(p)) {
            return objc2_app_kit::NSDragOperation::None;
        }
        if perform {
            self.trash_paths(paths);
        }
        objc2_app_kit::NSDragOperation::Move
    }

    fn trash_paths(&self, paths: Vec<PathBuf>) {
        let mut records = Vec::new();
        for p in paths {
            match fs_core::trash_item(&p) {
                Ok(in_trash) => records.push(fs_core::UndoRecord::Trashed {
                    original: p,
                    in_trash,
                }),
                Err(e) => self.report(
                    &format!("“{}” couldn't be moved to the Trash.", display_name(&p)),
                    &e,
                ),
            }
        }
        if !records.is_empty() {
            super::ops_queue::record(fs_core::UndoRecord::Batch(records));
        }
        self.reload();
        self.trash_changed();
    }

    /// ⇧⌘N: make "untitled folder" and start renaming it, like Finder.
    fn make_new_folder(&self) {
        match fs_core::new_folder(&self.location()) {
            Ok(p) => {
                super::ops_queue::record(fs_core::UndoRecord::Created { path: p.clone() });
                self.reload_then(move |me| {
                    if let Some(v) = me.current_view() {
                        v.select(std::slice::from_ref(&p));
                    }
                    me.start_rename();
                });
            }
            Err(e) => self.report("The folder couldn't be created.", &e),
        }
    }

    fn start_rename(&self) {
        let sel = self.drop_stale_results(&self.selection());
        let [p] = sel.as_slice() else { return };
        if super::util::background_mode() {
            return; // no text editing during background checks
        }
        let inline = self.current_view().is_some_and(|v| v.begin_rename(p));
        if !inline {
            self.ask_rename(p.clone());
        }
    }

    /// Rename sheet (icon and gallery views).
    fn ask_rename(&self, p: PathBuf) {
        let mtm = self.mtm();
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let alert = objc2_app_kit::NSAlert::new(mtm);
        alert.setMessageText(&ns(&format!("Rename “{name}”")));
        alert.addButtonWithTitle(&ns("Rename"));
        alert.addButtonWithTitle(&ns("Cancel"));
        let field = objc2_app_kit::NSTextField::textFieldWithString(&ns(&name), mtm);
        field.setFrame(NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(300.0, 24.0),
        ));
        alert.setAccessoryView(Some(&field));
        alert.window().setInitialFirstResponder(Some(&field));
        let weak = Weak::from_retained(&self.retain());
        let f2 = field.clone();
        let handler = block2::RcBlock::new(move |resp: objc2_app_kit::NSModalResponse| {
            if resp != objc2_app_kit::NSAlertFirstButtonReturn {
                return;
            }
            if let Some(me) = weak.load() {
                me.do_rename(&p, f2.stringValue().to_string().trim());
            }
        });
        alert.beginSheetModalForWindow_completionHandler(self.window(), Some(&handler));
    }

    fn do_rename(&self, old: &std::path::Path, new_name: &str) {
        match fs_core::rename_item(old, new_name) {
            Ok(new) => {
                super::ops_queue::record(fs_core::UndoRecord::Renamed {
                    from: old.to_path_buf(),
                    to: new.clone(),
                });
                self.reload_then(move |me| {
                    if let Some(v) = me.current_view() {
                        v.select(std::slice::from_ref(&new));
                    }
                });
            }
            Err(e) => {
                self.report(&format!("“{}” couldn't be renamed.", display_name(old)), &e);
                self.reload();
            }
        }
    }

    fn duplicate_selection(&self) {
        super::ops_queue::duplicate(self.selection());
    }

    /// Make Alias: a symlink named "<name> alias" next to each item.
    fn alias_selection(&self) {
        let mut records = Vec::new();
        for p in self.selection() {
            let Some(parent) = p.parent() else { continue };
            let name = format!(
                "{} alias",
                p.file_name().unwrap_or_default().to_string_lossy()
            );
            let link = parent.join(fs_core::unique_name(parent, &name));
            match std::os::unix::fs::symlink(&p, &link) {
                Ok(()) => records.push(fs_core::UndoRecord::Created { path: link }),
                Err(e) => self.report("The alias couldn't be made.", &fs_core::FsError::Io(e)),
            }
        }
        if !records.is_empty() {
            super::ops_queue::record(fs_core::UndoRecord::Batch(records));
        }
        self.reload();
        self.trash_changed();
    }

    fn compress_selection(&self) {
        let sel = self.selection();
        if sel.is_empty() {
            return;
        }
        let weak = Weak::from_retained(&self.retain());
        in_background(
            move || fs_core::compress(&sel),
            move |r| {
                let Some(me) = weak.load() else { return };
                match r {
                    Ok(zip) => {
                        super::ops_queue::record(fs_core::UndoRecord::Copied {
                            created: zip.clone(),
                        });
                        me.reload_then(move |me| {
                            if let Some(v) = me.current_view() {
                                v.select(std::slice::from_ref(&zip));
                            }
                        });
                    }
                    Err(e) => me.report("The items couldn't be compressed.", &e),
                }
            },
        );
    }

    /// Double-clicking a .zip expands it next to itself (like Archive Utility).
    fn expand_zip(&self, zip: PathBuf) {
        let weak = Weak::from_retained(&self.retain());
        in_background(
            move || fs_core::expand(&zip),
            move |r| {
                let Some(me) = weak.load() else { return };
                match r {
                    Ok(out) => {
                        super::ops_queue::record(fs_core::UndoRecord::Created {
                            path: out.clone(),
                        });
                        me.reload_then(move |me| {
                            if let Some(v) = me.current_view() {
                                v.select(std::slice::from_ref(&out));
                            }
                        });
                    }
                    Err(e) => me.report("The archive couldn't be expanded.", &e),
                }
            },
        );
    }

    /// The path bar's Copy Path: the whole path of the folder shown.
    fn copy_location_path(&self) {
        let pb = objc2_app_kit::NSPasteboard::generalPasteboard();
        pb.clearContents();
        // SAFETY: NSPasteboardTypeString is a valid type.
        pb.setString_forType(&ns(&self.location().to_string_lossy()), unsafe {
            objc2_app_kit::NSPasteboardTypeString
        });
    }

    /// For the context menu: None unless exactly one folder (not an app or package) is
    /// selected; Some(already in Favorites).
    fn favorite_state(&self, sel: &[PathBuf]) -> Option<bool> {
        let [p] = sel else { return None };
        if self.showing_trash() || !p.is_dir() {
            return None;
        }
        let ws = objc2_app_kit::NSWorkspace::sharedWorkspace();
        if ws.isFilePackageAtPath(&ns(&p.to_string_lossy())) {
            return None;
        }
        Some(self.ivars().sidebar.get().is_some_and(|sb| sb.is_favorite(p)))
    }

    fn add_selection_to_favorites(&self) {
        let Some(sb) = self.ivars().sidebar.get() else { return };
        for p in self.selection() {
            sb.add_favorite(&p);
        }
        sb.highlight(&self.location());
    }

    fn remove_selection_from_favorites(&self) {
        let Some(sb) = self.ivars().sidebar.get() else { return };
        for p in self.selection() {
            sb.remove_favorite(&p);
        }
        sb.highlight(&self.location());
    }

    fn copy_paths(&self) {
        let sel = self.selection();
        if sel.is_empty() {
            return;
        }
        let pb = objc2_app_kit::NSPasteboard::generalPasteboard();
        pb.clearContents();
        // SAFETY: NSPasteboardTypeString is a valid type.
        pb.setString_forType(&super::context_menu::path_string(&sel), unsafe {
            objc2_app_kit::NSPasteboardTypeString
        });
    }

    /// Share… (AirDrop first, then Mail, Messages, …).
    fn share_selection(&self) {
        let sel = self.selection();
        if sel.is_empty() {
            return;
        }
        let items: Vec<Retained<AnyObject>> = sel
            .iter()
            .map(|p| file_url(p).into_super().into_super())
            .collect();
        // SAFETY: file URLs are valid sharing items.
        let picker = unsafe {
            objc2_app_kit::NSSharingServicePicker::initWithItems(
                <objc2_app_kit::NSSharingServicePicker as objc2::AnyThread>::alloc(),
                &objc2_foundation::NSArray::from_retained_slice(&items),
            )
        };
        let view = self.content_host();
        let r = view.bounds();
        let anchor = NSRect::new(
            NSPoint::new(r.size.width / 2.0, r.size.height - 40.0),
            NSSize::new(1.0, 1.0),
        );
        picker.showRelativeToRect_ofView_preferredEdge(
            anchor,
            view,
            objc2_foundation::NSRectEdge::MinY,
        );
    }

    fn open_with_item(&self, sender: &NSMenuItem) {
        let Some(app) = sender
            .representedObject()
            .and_then(|o| o.downcast::<objc2_foundation::NSString>().ok())
        else {
            return;
        };
        self.open_selection_with(&PathBuf::from(app.to_string()));
    }

    fn open_selection_with(&self, app: &std::path::Path) {
        let sel = self.selection();
        if super::util::background_mode() {
            for p in &sel {
                super::testdriver::record_open(p);
            }
            return;
        }
        let urls: Vec<Retained<objc2_foundation::NSURL>> =
            sel.iter().map(|p| file_url(p)).collect();
        let ws = objc2_app_kit::NSWorkspace::sharedWorkspace();
        let config = objc2_app_kit::NSWorkspaceOpenConfiguration::configuration();
        ws.openURLs_withApplicationAtURL_configuration_completionHandler(
            &objc2_foundation::NSArray::from_retained_slice(&urls),
            &file_url(app),
            &config,
            None,
        );
    }

    /// Open With ▸ Other…: pick any app.
    fn open_with_chooser(&self) {
        let panel = objc2_app_kit::NSOpenPanel::openPanel(self.mtm());
        panel.setDirectoryURL(Some(&file_url(std::path::Path::new("/Applications"))));
        panel.setCanChooseDirectories(false);
        panel.setAllowsMultipleSelection(false);
        panel.setPrompt(Some(&ns("Open")));
        if panel.runModal() == objc2_app_kit::NSModalResponseOK
            && let Some(app) = panel.URL().and_then(|u| super::util::url_path(&u))
        {
            self.open_selection_with(&app);
        }
    }

    /// Toggle one of the seven color tags on the selection (off only if every item has it).
    fn toggle_tag_index(&self, i: isize) {
        let Some(tag) = fs_core::Tag::standard().into_iter().nth(i as usize) else {
            return;
        };
        let sel = self.selection();
        let all_have = sel
            .iter()
            .all(|p| fs_core::read_tags(p).iter().any(|t| t.name == tag.name));
        for p in &sel {
            let mut tags = fs_core::read_tags(p);
            tags.retain(|t| t.name != tag.name);
            if !all_have {
                tags.push(tag.clone());
            }
            if let Err(e) = fs_core::write_tags(p, &tags) {
                self.report("The tag couldn't be changed.", &e);
            }
        }
        self.reload();
    }

    fn toggle_quick_look(&self) {
        if super::util::background_mode() {
            return; // never show panels during background checks
        }
        if let Some(src) = self.ivars().ql_source.get() {
            src.set_items(&self.selection());
        }
        super::quicklook::toggle(self.mtm());
    }

    fn ql_begin(&self, panel: &objc2_quick_look_ui::QLPreviewPanel) {
        if let Some(src) = self.ivars().ql_source.get() {
            src.set_items(&self.selection());
            super::quicklook::attach(panel, src);
        }
    }

    fn services_requestor(
        &self,
        send: Option<&objc2_foundation::NSString>,
        ret: Option<&objc2_foundation::NSString>,
    ) -> *mut AnyObject {
        // SAFETY: NSPasteboardTypeFileURL is a valid constant.
        let file_url_type = unsafe { objc2_app_kit::NSPasteboardTypeFileURL };
        let sends_files = send.is_some_and(|t| {
            t.isEqualToString(file_url_type) || t.to_string() == "NSFilenamesPboardType"
        });
        if sends_files && ret.is_none() && !self.selection().is_empty() {
            self as *const Self as *mut AnyObject
        } else {
            std::ptr::null_mut()
        }
    }

    fn write_selection_to(&self, pb: &objc2_app_kit::NSPasteboard) -> bool {
        let sel = self.selection();
        if sel.is_empty() {
            return false;
        }
        pb.clearContents();
        let urls: Vec<
            Retained<objc2::runtime::ProtocolObject<dyn objc2_app_kit::NSPasteboardWriting>>,
        > = sel
            .iter()
            .map(|p| objc2::runtime::ProtocolObject::from_retained(file_url(p)))
            .collect();
        pb.writeObjects(&objc2_foundation::NSArray::from_retained_slice(&urls))
    }

    /// Reload, then run `then` once the new listing is on screen.
    fn reload_then(&self, then: impl FnOnce(&Self) + 'static) {
        *self.ivars().after_load.borrow_mut() = Some(Box::new(then));
        self.reload();
    }

    /// ⌘C: put the selected items on the clipboard as files.
    fn copy_selection(&self) {
        let sel = self.selection();
        if sel.is_empty() {
            return;
        }
        let pb = objc2_app_kit::NSPasteboard::generalPasteboard();
        pb.clearContents();
        let urls: Vec<
            Retained<objc2::runtime::ProtocolObject<dyn objc2_app_kit::NSPasteboardWriting>>,
        > = sel
            .iter()
            .map(|p| objc2::runtime::ProtocolObject::from_retained(file_url(p)))
            .collect();
        pb.writeObjects(&objc2_foundation::NSArray::from_retained_slice(&urls));
    }

    /// ⌘V copies clipboard files here; ⌥⌘V ("Move Item Here") moves them.
    fn paste_here(&self, op: fs_core::DropOp) {
        let paths =
            super::dragdrop::pasteboard_paths(&objc2_app_kit::NSPasteboard::generalPasteboard());
        let dest = self.location();
        // Pasting into the same folder makes copies ("name 2"), like Finder.
        if !paths.is_empty() && !paths.iter().any(|p| dest.starts_with(p)) {
            super::ops_queue::submit(op, paths, dest);
        }
    }

    fn undo_last(&self) {
        super::ops_queue::undo(); // results arrive through the folder watchers
    }

    /// Double-click / Return in the content: the first supported file opens in the Ferrite
    /// Viewer (when the setting is on), stepping through its folder in this window's sort; the
    /// viewer shows one file, so everything else goes to `open_paths`. ⌘O and Open always use
    /// `open_paths`.
    pub fn activate_paths(&self, paths: &[PathBuf]) {
        let mut rest = Vec::new();
        let mut viewed = false;
        for p in paths {
            match (!viewed).then(|| viewer_target(p)).flatten() {
                Some(t) => {
                    self.view_in_viewer(&t);
                    viewed = true;
                }
                None => rest.push(p.clone()),
            }
        }
        if !rest.is_empty() {
            self.open_paths(&rest);
        }
    }

    /// Show `p` in the Ferrite Viewer with this window's sort.
    pub fn view_in_viewer(&self, p: &Path) {
        let (key, ascending) = self.ivars().state.borrow().sort;
        super::viewer_link::open_in_viewer(p, key, ascending);
    }

    /// Open items like Finder: folders (and non-app packages) navigate; everything else
    /// opens in its default app.
    pub fn open_paths(&self, paths: &[PathBuf]) {
        let paths = self.drop_stale_results(paths);
        let paths = paths.as_slice();
        if paths
            .iter()
            .any(|p| p.is_dir() && !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("app")))
        {
            self.leave_search_ui(); // opening a folder from results browses it
        }
        let ws = objc2_app_kit::NSWorkspace::sharedWorkspace();
        let mut navigated = false;
        for p in paths {
            let is_app = p.extension().is_some_and(|e| e.eq_ignore_ascii_case("app"));
            if p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip")) {
                self.expand_zip(p.clone());
                continue;
            }
            if p.is_dir() && !is_app && !ws.isFilePackageAtPath(&ns(&p.to_string_lossy())) {
                if !navigated {
                    self.navigate(p.clone());
                    navigated = true;
                }
            } else if super::util::background_mode() {
                super::testdriver::record_open(p); // never launch other apps during background checks
            } else {
                ws.openURL(&file_url(p));
            }
        }
    }

    /// Re-read the current folder in the background and refresh the content view.
    pub fn reload(&self) {
        let mode = self.ivars().state.borrow().view;
        self.install_view(mode);
        self.sync_preview_pane(); // a folder's saved view may be the gallery
        let (path, show_hidden, sort) = {
            let st = self.ivars().state.borrow();
            (st.location.clone(), st.show_hidden, st.sort)
        };
        if let Some(list) = self.ivars().list.get() {
            list.set_sort_indicator(sort.0, sort.1);
        }
        let generation = self.ivars().generation.get() + 1;
        self.ivars().generation.set(generation);
        let weak = Weak::from_retained(&self.retain());
        let opts = fs_core::ListOptions { show_hidden };
        in_background(
            move || fs_core::list_dir(&path, &opts),
            move |result| {
                let Some(me) = weak.load() else { return };
                if me.ivars().generation.get() != generation {
                    return; // a newer load is on its way
                }
                me.show_listing(result, show_hidden);
            },
        );
    }

    fn show_listing(
        &self,
        result: Result<Vec<fs_core::Entry>, fs_core::FsError>,
        show_hidden: bool,
    ) {
        let label = self.ivars().placeholder.get().expect("built");
        let entries = match result {
            Ok(v) => {
                label.setHidden(!v.is_empty());
                label.setStringValue(&ns("Folder is empty"));
                v
            }
            Err(fs_core::FsError::PermissionDenied(_)) => {
                label.setHidden(false);
                let cloud = self.location().starts_with(home().join("Library/CloudStorage"));
                label.setStringValue(&ns(if cloud {
                    "macOS won't let Ferrite read this cloud folder.\nMake sure its app (for example Google Drive) is running and signed in, then try again."
                } else {
                    "You don't have permission to see this folder's contents."
                }));
                Vec::new()
            }
            Err(fs_core::FsError::NotFound(_)) => {
                self.relocate_to_survivor();
                return;
            }
            Err(e) => {
                label.setHidden(false);
                label.setStringValue(&ns(&format!("Couldn't read this folder: {e}")));
                Vec::new()
            }
        };
        *self.ivars().entries.borrow_mut() =
            std::sync::Arc::new(with_folder_sizes(entries, &self.location()));
        self.apply_filter(show_hidden);
        if self.ivars().first_listing_epoch.get() == 0.0 {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            self.ivars().first_listing_epoch.set(now.as_secs_f64());
        }
        if let Some(f) = self.ivars().after_load.borrow_mut().take() {
            f(self);
        }
    }

    /// Show the current listing, narrowed by the search text (case-insensitive name match).
    fn apply_filter(&self, show_hidden: bool) {
        let searching = self
            .ivars()
            .search
            .borrow()
            .as_ref()
            .map(|s| s.results.clone());
        let all = searching
            .clone()
            .unwrap_or_else(|| self.ivars().entries.borrow().clone());
        let q = if searching.is_some() {
            String::new()
        } else {
            self.ivars().filter.borrow().to_lowercase()
        };
        let (key, asc) = self.ivars().state.borrow().sort;
        let mut v: Vec<fs_core::Entry> = if q.is_empty() {
            (*all).clone()
        } else {
            all.iter()
                .filter(|e| e.name.to_lowercase().contains(&q))
                .cloned()
                .collect()
        };
        fs_core::sort_entries(&mut v, key, asc);
        let shown = std::sync::Arc::new(v);
        if let Some(v) = self.current_view() {
            self.ivars().shown_count.set(shown.len());
            v.show(shown, show_hidden);
        }
        self.update_status(); // after the count changes, not before the load finishes
        self.refresh_preview(); // the shown item may have changed or gone
    }

    pub fn state(&self) -> std::cell::Ref<'_, BrowserState> {
        self.ivars().state.borrow()
    }

    pub fn content_host(&self) -> &NSView {
        self.ivars().content.get().expect("built")
    }

    pub fn is_showing(&self, p: &Path) -> bool {
        self.location() == p
    }
}

fn expand_tilde(s: &str) -> PathBuf {
    if s == "~" {
        home()
    } else if let Some(rest) = s.strip_prefix("~/") {
        home().join(rest)
    } else {
        PathBuf::from(s)
    }
}

/// Release a RefCell borrow before running `f` (which may borrow again).
fn drop_then<B, T>(borrow: B, f: impl FnOnce() -> T) -> T {
    drop(borrow);
    f()
}

/// The index status changed: refresh every window's status bar.
pub fn refresh_all_status() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let ready = matches!(
        super::index_service::status(),
        super::index_service::Status::Ready { .. }
    );
    for w in FerriteAppDelegate::shared(mtm).windows() {
        w.update_status();
        if ready {
            w.refill_folder_sizes(); // the index just became usable
        }
    }
    if ready {
        super::tool_window::index_ready();
    }
    super::settings::refresh_search();
}

/// Folder sizes from the index, filled in once per listing (not on every keystroke).
fn with_folder_sizes(mut entries: Vec<fs_core::Entry>, dir: &Path) -> Vec<fs_core::Entry> {
    if let Some(sizes) = super::index_service::child_folder_sizes(dir) {
        for e in entries.iter_mut().filter(|e| e.flags.is_dir()) {
            e.size = sizes.get(&e.name).copied().unwrap_or(0);
        }
    }
    entries
}

// ---------- whole-disk search ----------

impl BrowserWindowController {
    fn set_search_text(&self, text: String) {
        let text = text.trim().to_string();
        if text.is_empty() {
            self.end_search();
            return;
        }
        if self.ivars().search.borrow().is_none() {
            let folder = self.location();
            *self.ivars().search.borrow_mut() = Some(Search {
                source: Source::Text,
                text: String::new(),
                removed: Vec::new(),
                extra: Vec::new(),
                folder_scope: false,
                folder: folder.clone(),
                include_system: false,
                chips: Vec::new(),
                results: std::sync::Arc::new(Vec::new()),
                prev_selection: self.selection(),
            });
            if let Some(bar) = self.ivars().search_bar.get() {
                bar.set_folder_name(&display_name(&folder));
                bar.set_scope_folder(false);
                bar.set_include_system(false);
                bar.set_chips(&[]);
                bar.set_count("Searching…");
                bar.set_visible(true);
            }
            if let Some(l) = self.ivars().list.get() {
                l.set_search_mode(true);
            }
        }
        if let Some(s) = self.ivars().search.borrow_mut().as_mut() {
            s.text = text;
        }
        self.ivars().search_t0.set(Some(std::time::Instant::now()));
        self.schedule_search(60);
    }

    /// Run the search after `ms` unless another keystroke comes first.
    fn schedule_search(&self, ms: u64) {
        let generation = self.ivars().search_gen.get() + 1;
        self.ivars().search_gen.set(generation);
        let weak = dispatch2::MainThreadBound::new(Weak::from_retained(&self.retain()), self.mtm());
        dispatch2::DispatchQueue::main()
            .after(
                dispatch2::DispatchTime::NOW.time(ms as i64 * 1_000_000),
                move || {
                    let mtm = MainThreadMarker::new().expect("main");
                    if let Some(w) = weak.into_inner(mtm).load()
                        && w.ivars().search_gen.get() == generation
                    {
                        w.run_search();
                    }
                },
            )
            .ok();
    }

    fn build_query(&self) -> Option<query::Query> {
        let st = self.ivars().search.borrow();
        let s = st.as_ref()?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let tz = objc2_foundation::NSTimeZone::localTimeZone().secondsFromGMT() as i32;
        let mut q = query::parse(&s.text, now, tz, &home());
        q.chips.retain(|c| !s.removed.contains(c));
        for c in &s.extra {
            if !q.chips.contains(c) {
                q.chips.push(c.clone());
            }
        }
        q.include_system = s.include_system;
        q.show_hidden = self.ivars().state.borrow().show_hidden;
        q.scope = s.folder_scope.then(|| s.folder.clone());
        q.excluded = prefs::load_search_exclusions();
        Some(q)
    }

    fn run_search(&self) {
        let source = self
            .ivars()
            .search
            .borrow()
            .as_ref()
            .map(|s| s.source.clone());
        let generation = self.ivars().search_gen.get();
        let weak = Weak::from_retained(&self.retain());
        let current = move |w: &Self| {
            w.ivars().search_gen.get() == generation && w.ivars().search.borrow().is_some()
        };
        match source {
            None => return,
            Some(Source::Recents) => {
                super::index_service::recents(200, move |rows| {
                    let Some(w) = weak.load() else { return };
                    if current(&w) {
                        w.show_results(
                            rows.iter().map(super::results::to_entry).collect(),
                            String::new(),
                        );
                    }
                });
                return;
            }
            Some(Source::Tag(tag)) => {
                let under = std::env::var_os("FERRITE_INDEX_ROOTS")
                    .and_then(|r| std::env::split_paths(&r).next());
                in_background(
                    move || {
                        super::results::entries_for(&super::results::tagged(&tag, under.as_deref()))
                    },
                    move |rows| {
                        let Some(w) = weak.load() else { return };
                        if current(&w) {
                            w.show_results(rows, String::new());
                        }
                    },
                );
                return;
            }
            Some(Source::Trash) => {
                in_background(super::disk_tools::trash_entries, move |r| {
                    let Some(w) = weak.load() else { return };
                    if current(&w) {
                        match r {
                            Ok(rows) => {
                                let n = rows.len();
                                w.show_results(rows, format!("{n} item{}", if n == 1 { "" } else { "s" }));
                            }
                            Err(e) => {
                                w.show_results(Vec::new(), String::new());
                                if let Some(label) = w.ivars().placeholder.get() {
                                    label.setStringValue(&ns(&e));
                                }
                            }
                        }
                    }
                });
                return;
            }
            Some(Source::Text) => {}
        }
        let Some(q) = self.build_query() else { return };
        if let Some(s) = self.ivars().search.borrow_mut().as_mut() {
            s.chips = q.chips.clone();
        }
        if let Some(bar) = self.ivars().search_bar.get() {
            bar.set_chips(&q.chips.iter().map(query::Chip::label).collect::<Vec<_>>());
        }
        if let Some(tag) = query::spotlight_tag(&q) {
            // Tags are in Spotlight, not in the index: reading every file's tag would take minutes.
            let under = q.scope.clone().or_else(|| {
                std::env::var_os("FERRITE_INDEX_ROOTS")
                    .and_then(|r| std::env::split_paths(&r).next())
            });
            let weak = Weak::from_retained(&self.retain());
            in_background(
                move || {
                    super::results::entries_for(&super::results::tagged(&tag, under.as_deref()))
                },
                move |rows: Vec<fs_core::Entry>| {
                    let Some(w) = weak.load() else { return };
                    if w.ivars().search_gen.get() == generation
                        && w.ivars().search.borrow().is_some()
                    {
                        let n = rows.len();
                        let s = if n == 1 { "" } else { "s" };
                        w.show_results(rows, format!("{n} result{s} (Spotlight)"));
                    }
                },
            );
            return;
        }
        if q.is_empty() {
            self.show_results(Vec::new(), "0 results".into());
            return;
        }
        let weak = Weak::from_retained(&self.retain());
        super::index_service::query(q, 1000, move |r| {
            let Some(w) = weak.load() else { return };
            if w.ivars().search_gen.get() != generation || w.ivars().search.borrow().is_none() {
                return; // a newer search (or none) replaced this one
            }
            let n = r.total;
            let text = format!(
                "{} result{} in {} ms",
                super::index_service::group(n as u64),
                if n == 1 { "" } else { "s" },
                r.elapsed.as_millis()
            );
            w.show_results(r.rows.iter().map(super::results::to_entry).collect(), text);
        });
    }

    fn show_results(&self, rows: Vec<fs_core::Entry>, count: String) {
        let special = self
            .ivars()
            .search
            .borrow()
            .as_ref()
            .is_some_and(|s| s.source != Source::Text);
        if let Some(tb) = self.ivars().trash_bar.get() {
            let trash = self.showing_trash();
            tb.set_visible(trash);
            tb.set_has_items(trash && !rows.is_empty());
        }
        let label = self.ivars().placeholder.get().expect("built");
        label.setHidden(!(special && rows.is_empty()));
        if special && rows.is_empty() {
            label.setStringValue(&ns("No items"));
        }
        if let Some(s) = self.ivars().search.borrow_mut().as_mut() {
            s.results = std::sync::Arc::new(rows);
        }
        if let Some(t0) = self.ivars().search_t0.take() {
            self.ivars()
                .last_search_ui_ms
                .set(t0.elapsed().as_secs_f64() * 1000.0);
        }
        if let Some(bar) = self.ivars().search_bar.get() {
            bar.set_count(&count);
        }
        let hidden = self.ivars().state.borrow().show_hidden;
        self.apply_filter(hidden);
    }

    /// Hide the search bar and forget the search (the caller decides what to show next).
    fn leave_search_ui(&self) -> Option<Search> {
        let s = self.ivars().search.borrow_mut().take()?;
        self.ivars()
            .search_gen
            .set(self.ivars().search_gen.get() + 1);
        if let Some(bar) = self.ivars().search_bar.get() {
            bar.set_visible(false);
        }
        if let Some(tb) = self.ivars().trash_bar.get() {
            tb.set_visible(false);
            tb.set_has_items(false);
        }
        if let Some(l) = self.ivars().list.get() {
            l.set_search_mode(false);
        }
        self.clear_search_field();
        if s.source != Source::Text {
            self.window().setTitle(&ns(&display_name(&self.location())));
            if let Some(label) = self.ivars().placeholder.get() {
                label.setHidden(true);
            }
            let hidden = self.ivars().state.borrow().show_hidden;
            self.apply_filter(hidden);
        }
        Some(s)
    }

    /// Escape / cleared field: back to the folder with the selection it had.
    fn end_search(&self) {
        let Some(s) = self.leave_search_ui() else {
            return;
        };
        let hidden = self.ivars().state.borrow().show_hidden;
        self.apply_filter(hidden);
        if let Some(v) = self.current_view() {
            v.select(&s.prev_selection);
        }
    }

    fn clear_search_field(&self) {
        let Some(tb) = self.window().toolbar() else {
            return;
        };
        for item in tb.items().iter() {
            if item.itemIdentifier().to_string() == super::toolbar::SEARCH_ID
                && let Ok(si) = item.downcast::<objc2_app_kit::NSSearchToolbarItem>()
            {
                si.searchField().setStringValue(&ns(""));
            }
        }
    }

    fn set_search_scope(&self, folder: bool) {
        if let Some(s) = self.ivars().search.borrow_mut().as_mut() {
            s.folder_scope = folder;
        }
        if let Some(bar) = self.ivars().search_bar.get() {
            bar.set_scope_folder(folder);
        }
        self.schedule_search(0);
    }

    fn set_search_system(&self, on: bool) {
        if let Some(s) = self.ivars().search.borrow_mut().as_mut() {
            s.include_system = on;
        }
        self.schedule_search(0);
    }

    fn remove_search_chip(&self, i: usize) {
        if let Some(s) = self.ivars().search.borrow_mut().as_mut()
            && let Some(c) = s.chips.get(i).cloned()
        {
            s.extra.retain(|x| *x != c);
            s.removed.push(c);
        }
        self.schedule_search(0);
    }

    fn show_filters_menu(&self, sender: &objc2_app_kit::NSButton) {
        let mtm = self.mtm();
        let menu = objc2_app_kit::NSMenu::new(mtm);
        for (i, (label, _)) in super::search_bar::FILTERS.iter().enumerate() {
            // SAFETY: plain menu item; self implements addSearchFilter:.
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    &ns(label),
                    Some(sel!(addSearchFilter:)),
                    &ns(""),
                )
            };
            // SAFETY: self outlives the menu.
            unsafe { item.setTarget(Some(self)) };
            item.setTag(i as isize);
            menu.addItem(&item);
        }
        let at = NSPoint::new(0.0, sender.bounds().size.height + 4.0);
        menu.popUpMenuPositioningItem_atLocation_inView(None, at, Some(sender));
    }

    fn add_search_filter(&self, i: usize) {
        let Some((_, words)) = super::search_bar::FILTERS.get(i) else {
            return;
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let tz = objc2_foundation::NSTimeZone::localTimeZone().secondsFromGMT() as i32;
        let parsed = query::parse(words, now, tz, &home());
        if let Some(s) = self.ivars().search.borrow_mut().as_mut() {
            for c in parsed.chips {
                s.removed.retain(|x| *x != c);
                if !s.extra.contains(&c) {
                    s.extra.push(c);
                }
            }
        }
        self.schedule_search(0);
    }

    /// Results can be out of date for a moment: drop items that are gone and say so.
    fn drop_stale_results(&self, paths: &[PathBuf]) -> Vec<PathBuf> {
        if self.ivars().search.borrow().is_none() {
            return paths.to_vec();
        }
        let gone = super::results::missing(paths);
        if gone.is_empty() {
            return paths.to_vec();
        }
        if let Some(s) = self.ivars().search.borrow_mut().as_mut() {
            let kept: Vec<fs_core::Entry> = s
                .results
                .iter()
                .filter(|e| !gone.contains(&e.path))
                .cloned()
                .collect();
            s.results = std::sync::Arc::new(kept);
        }
        let hidden = self.ivars().state.borrow().show_hidden;
        self.apply_filter(hidden);
        if !super::util::background_mode() {
            let alert = objc2_app_kit::NSAlert::new(self.mtm());
            alert.setMessageText(&ns(&format!(
                "The item “{}” can’t be found.",
                display_name(&gone[0])
            )));
            alert.setInformativeText(&ns(
                "It may have been moved or deleted since the search ran.",
            ));
            alert.beginSheetModalForWindow_completionHandler(self.window(), None);
        }
        paths
            .iter()
            .filter(|p| !gone.contains(p))
            .cloned()
            .collect()
    }

    /// ⌘R: leave the search and show the selected result in its folder.
    fn show_in_enclosing_folder(&self) {
        let sel = self.drop_stale_results(&self.selection());
        let Some(p) = sel.first().cloned() else {
            return;
        };
        let Some(parent) = p.parent().map(Path::to_path_buf) else {
            return;
        };
        self.leave_search_ui();
        self.navigate(parent);
        *self.ivars().after_load.borrow_mut() = Some(Box::new(move |w: &Self| {
            if let Some(v) = w.current_view() {
                v.select(std::slice::from_ref(&p));
            }
        }));
    }

    /// Recents or a tag: a results list without the search bar.
    fn show_special(&self, source: Source) {
        self.leave_search_ui();
        let title = match &source {
            Source::Recents => "Recents".to_string(),
            Source::Trash => "Trash".to_string(),
            Source::Tag(t) => t.clone(),
            Source::Text => String::new(),
        };
        *self.ivars().search.borrow_mut() = Some(Search {
            source,
            text: String::new(),
            removed: Vec::new(),
            extra: Vec::new(),
            folder_scope: false,
            folder: self.location(),
            include_system: false,
            chips: Vec::new(),
            results: std::sync::Arc::new(Vec::new()),
            prev_selection: self.selection(),
        });
        self.window().setTitle(&ns(&title));
        if let Some(l) = self.ivars().list.get() {
            l.set_search_mode(true);
        }
        self.show_results(Vec::new(), String::new());
        self.ivars()
            .search_gen
            .set(self.ivars().search_gen.get() + 1);
        self.run_search();
    }

    fn set_search_field_text(&self, text: &str) {
        let Some(tb) = self.window().toolbar() else {
            return;
        };
        for item in tb.items().iter() {
            if item.itemIdentifier().to_string() == super::toolbar::SEARCH_ID
                && let Ok(si) = item.downcast::<objc2_app_kit::NSSearchToolbarItem>()
            {
                si.searchField().setStringValue(&ns(text));
            }
        }
    }

    fn run_saved_search(&self, saved: crate::model::SavedSearch) {
        self.leave_search_ui();
        self.set_search_field_text(&saved.text);
        self.set_search_text(saved.text.clone());
        let folder = if let Some(s) = self.ivars().search.borrow_mut().as_mut() {
            s.include_system = saved.include_system;
            if let Some(f) = saved.folder.clone() {
                s.folder = f;
                s.folder_scope = true;
            }
            Some((s.folder.clone(), s.folder_scope))
        } else {
            None
        };
        if let (Some(bar), Some((f, scoped))) = (self.ivars().search_bar.get(), folder) {
            bar.set_folder_name(&display_name(&f));
            bar.set_scope_folder(scoped);
            bar.set_include_system(saved.include_system);
        }
        self.schedule_search(0);
    }

    /// "Save" in the search bar: keep this search in the sidebar.
    fn save_search(&self) {
        let saved = {
            let st = self.ivars().search.borrow();
            let Some(s) = st.as_ref().filter(|s| s.source == Source::Text) else {
                return;
            };
            crate::model::SavedSearch {
                name: s.text.clone(),
                text: s.text.clone(),
                folder: s.folder_scope.then(|| s.folder.clone()),
                include_system: s.include_system,
            }
        };
        let name = if super::util::background_mode() {
            Some(saved.name.clone())
        } else {
            let alert = objc2_app_kit::NSAlert::new(self.mtm());
            alert.setMessageText(&ns("Save Search"));
            alert.setInformativeText(&ns(
                "Name this search. It appears in the sidebar under Saved Searches.",
            ));
            let field = NSTextField::initWithFrame(
                NSTextField::alloc(self.mtm()),
                NSRect::new(
                    NSPoint::new(0.0, 0.0),
                    objc2_foundation::NSSize::new(260.0, 24.0),
                ),
            );
            field.setStringValue(&ns(&saved.name));
            alert.setAccessoryView(Some(&field));
            alert.addButtonWithTitle(&ns("Save"));
            alert.addButtonWithTitle(&ns("Cancel"));
            (alert.runModal() == objc2_app_kit::NSAlertFirstButtonReturn)
                .then(|| field.stringValue().to_string().trim().to_string())
                .filter(|n| !n.is_empty())
        };
        if let (Some(name), Some(sb)) = (name, self.ivars().sidebar.get()) {
            sb.add_saved_search(saved.renamed(&name));
        }
    }

    /// The sidebar, for background checks of its rows.
    pub fn test_sidebar_controller(&self) -> Option<Retained<super::sidebar::SidebarController>> {
        self.ivars().sidebar.get().cloned()
    }

    pub fn test_sidebar(&self, what: &str) {
        let item = match what {
            "recents" => SidebarItem::Recents,
            "trash" => SidebarItem::Trash,
            t if t.starts_with("tag:") => match fs_core::Tag::standard()
                .into_iter()
                .find(|x| x.name.eq_ignore_ascii_case(&t[4..]))
            {
                Some(tag) => SidebarItem::Tag(tag),
                None => return,
            },
            s if s.starts_with("saved:") => {
                let Some(sb) = self.ivars().sidebar.get() else {
                    return;
                };
                match sb.saved_searches().into_iter().find(|x| x.name == s[6..]) {
                    Some(x) => SidebarItem::SavedSearch(x),
                    None => return,
                }
            }
            _ => return,
        };
        if let Some(sb) = self.ivars().sidebar.get() {
            sb.test_select_item(&item);
        }
    }
    /// What the last Put Back did ("put back N unknown N failed N").
    pub fn test_last_put_back(&self) -> String {
        self.ivars().last_put_back.borrow().clone()
    }
    pub fn test_save_search(&self) {
        self.save_search();
    }
    /// (name, size shown) for each row of the list view.
    pub fn test_row_sizes(&self) -> String {
        self.ivars()
            .list
            .get()
            .map(|l| l.row_sizes())
            .unwrap_or_default()
            .iter()
            .map(|(n, s)| format!("{n}={s}"))
            .collect::<Vec<_>>()
            .join(";")
    }

    /// Show in Ferrite (from the viewer): go to `p`'s folder and select it.
    pub fn reveal(&self, p: PathBuf) {
        let Some(parent) = p.parent().filter(|d| d.is_dir()).map(PathBuf::from) else { return };
        let select = move |w: &Self| {
            if let Some(v) = w.current_view() {
                v.select(std::slice::from_ref(&p));
            }
            w.selection_did_change(); // programmatic selection doesn't fire the views' delegates
        };
        if self.location() == parent && !self.is_searching() {
            select(self);
        } else {
            *self.ivars().after_load.borrow_mut() = Some(Box::new(select));
            self.navigate(parent);
        }
    }

    /// Select `p` once the folder being loaded is shown (quick panel's ⌘Return).
    pub fn select_after_load(&self, p: PathBuf) {
        *self.ivars().after_load.borrow_mut() = Some(Box::new(move |w: &Self| {
            if let Some(v) = w.current_view() {
                v.select(std::slice::from_ref(&p));
            }
        }));
    }

    fn refill_folder_sizes(&self) {
        let entries = (*self.ivars().entries.borrow().clone()).clone();
        if !entries.iter().any(|e| e.flags.is_dir() && e.size == 0) {
            return;
        }
        *self.ivars().entries.borrow_mut() =
            std::sync::Arc::new(with_folder_sizes(entries, &self.location()));
        if !self.is_searching() {
            let hidden = self.ivars().state.borrow().show_hidden;
            self.apply_filter(hidden);
        }
    }

    pub fn is_searching(&self) -> bool {
        self.ivars().search.borrow().is_some()
    }

    // ----- background-check hooks -----

    pub fn test_search_mac(&self, text: &str) {
        self.set_search_text(text.to_string());
    }
    pub fn test_set_scope(&self, folder: bool) {
        self.set_search_scope(folder);
    }
    pub fn test_remove_chip(&self, i: usize) {
        self.remove_search_chip(i);
    }
    /// "chips PDF|> 5 MB || 2 results in 1 ms"
    pub fn test_chips_label(&self) -> String {
        let chips = self
            .ivars()
            .search
            .borrow()
            .as_ref()
            .map(|s| {
                s.chips
                    .iter()
                    .map(query::Chip::label)
                    .collect::<Vec<_>>()
                    .join("|")
            })
            .unwrap_or_default();
        let count = self
            .ivars()
            .search_bar
            .get()
            .map(|b| b.count_text())
            .unwrap_or_default();
        format!(
            "chips {chips} || {count} || keystroke to results {:.1} ms",
            self.ivars().last_search_ui_ms.get()
        )
    }
    /// Select the result named `name` and open it (as a double-click would).
    pub fn test_open_result(&self, name: &str) {
        let path = self.ivars().search.borrow().as_ref().and_then(|s| {
            s.results
                .iter()
                .find(|e| e.name == name)
                .map(|e| e.path.clone())
        });
        if let Some(p) = path {
            if let Some(v) = self.current_view() {
                v.select(std::slice::from_ref(&p));
            }
            self.activate_paths(&[p]);
        }
    }
}

/// What a double-click does with one item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Route {
    Viewer,
    Navigate,
    ExpandZip,
    DefaultApp,
}

/// The double-click decision. `is_dir`: a folder Ferrite browses (apps and other packages are
/// not); `pref`: the "Double-Click Opens in Ferrite Viewer" setting.
pub(super) fn route(kind: &preview::Kind, is_dir: bool, pref: bool) -> Route {
    if is_dir {
        Route::Navigate
    } else if *kind == preview::Kind::Archive(preview::ArchiveFormat::Zip) {
        Route::ExpandZip
    } else if pref && preview::double_click_to_viewer(kind) {
        Route::Viewer
    } else {
        Route::DefaultApp
    }
}

/// Follow a Finder alias or symlink to its target (no UI, no mounting); the path itself if it
/// isn't one or can't be resolved.
fn resolve_alias(p: &Path) -> PathBuf {
    use objc2_foundation::{NSURL, NSURLBookmarkResolutionOptions};
    let opts = NSURLBookmarkResolutionOptions::WithoutUI | NSURLBookmarkResolutionOptions::WithoutMounting;
    NSURL::URLByResolvingAliasFileAtURL_options_error(&file_url(p), opts)
        .ok()
        .and_then(|u| super::util::url_path(&u))
        .unwrap_or_else(|| p.to_path_buf())
}

/// The kind that decides where `p` (a regular file) opens. Cloud-only files are judged by
/// their name alone, so deciding never downloads them; a name outside the known tables counts
/// as Binary (opens in its app, as before the viewer existed).
fn routing_kind(p: &Path, meta: &std::fs::Metadata) -> preview::Kind {
    if super::preview_pane::is_dataless(p, meta) {
        preview::kind_from_name(p).unwrap_or(preview::Kind::Binary)
    } else {
        super::preview_pane::detect(p)
    }
}

/// The file to show in the Ferrite Viewer when `p` is double-clicked (aliases resolved), or
/// None when it opens some other way (folder, zip, package, app, unsupported kind, setting off).
pub(super) fn viewer_target(p: &Path) -> Option<PathBuf> {
    if !prefs::load_double_click_viewer() {
        return None;
    }
    let target = resolve_alias(p);
    let meta = std::fs::metadata(&target).ok().filter(|m| m.is_file())?;
    if route(&routing_kind(&target, &meta), false, true) != Route::Viewer {
        return None;
    }
    // A name outside the tables that sniffed as text: the viewer only if no app claims it.
    if preview::kind_from_name(&target).is_none()
        && !preview::sniffed_opens_in_viewer(has_default_app(&target))
    {
        return None;
    }
    Some(target)
}

/// Whether LaunchServices names an app that opens `p`.
fn has_default_app(p: &Path) -> bool {
    objc2_app_kit::NSWorkspace::sharedWorkspace()
        .URLForApplicationToOpenURL(&file_url(p))
        .is_some()
}

/// Whether the context menu offers "Open in Ferrite Viewer" for `p`.
pub(super) fn can_view(p: &Path) -> bool {
    let target = resolve_alias(p);
    std::fs::metadata(&target)
        .ok()
        .filter(|m| m.is_file())
        .is_some_and(|m| preview::viewer_supports(&routing_kind(&target, &m)))
}

#[cfg(test)]
mod cloud_tests {
    use super::{cloud_drive_destination, describe_error, home};

    #[test]
    fn dropping_on_a_cloud_drive_row_lands_in_my_drive_when_it_exists() {
        let t = tempfile::tempdir().unwrap();
        let other = t.path().join("Documents");
        assert_eq!(cloud_drive_destination(other.clone()), other);
        // Not in ~/Library/CloudStorage: untouched, even with a "My Drive" inside.
        std::fs::create_dir_all(other.join("My Drive")).unwrap();
        assert_eq!(cloud_drive_destination(other.clone()), other);
        // In it but without "My Drive" (OneDrive, Dropbox): untouched.
        let root = home().join("Library/CloudStorage/NoSuchDrive-test");
        assert_eq!(cloud_drive_destination(root.clone()), root);
    }

    #[test]
    fn permission_errors_on_a_cloud_root_explain_the_drive_folder() {
        let root = home().join("Library/CloudStorage/GoogleDrive-me@example.com");
        let e = fs_core::FsError::PermissionDenied(root);
        assert!(describe_error(&e).contains("My Drive"));
        let e = fs_core::FsError::PermissionDenied(home().join("Documents/x"));
        assert!(!describe_error(&e).contains("My Drive"));
    }
}

#[cfg(test)]
mod route_tests {
    use super::{Route, route};
    use std::path::Path;

    fn kind(name: &str) -> preview::Kind {
        preview::detect(Path::new(name), b"")
    }

    #[test]
    fn markdown_follows_the_preference() {
        assert_eq!(route(&kind("notes.md"), false, true), Route::Viewer);
        assert_eq!(route(&kind("notes.md"), false, false), Route::DefaultApp);
    }

    #[test]
    fn zip_expands_and_iwork_opens_in_its_app() {
        assert_eq!(route(&kind("a.zip"), false, true), Route::ExpandZip);
        assert_eq!(route(&kind("a.zip"), false, false), Route::ExpandZip);
        assert_eq!(route(&kind("letter.pages"), false, true), Route::DefaultApp);
    }

    #[test]
    fn folders_navigate() {
        assert_eq!(route(&kind("folder"), true, true), Route::Navigate);
        assert_eq!(route(&kind("folder"), true, false), Route::Navigate);
    }

    #[test]
    fn meshes_go_to_the_viewer() {
        assert_eq!(route(&kind("part.3mf"), false, true), Route::Viewer);
        assert_eq!(route(&kind("part.stl"), false, true), Route::Viewer);
    }

    #[test]
    fn cloud_only_names_outside_the_tables_open_in_their_app() {
        // routing_kind for a dataless file: name only, unknown → Binary.
        let k = |n: &str| preview::kind_from_name(Path::new(n)).unwrap_or(preview::Kind::Binary);
        assert_eq!(route(&k("art.psd"), false, true), Route::DefaultApp);
        assert_eq!(route(&k("disk.dmg"), false, true), Route::DefaultApp);
        assert_eq!(route(&k("README"), false, true), Route::DefaultApp);
        assert_eq!(route(&k("notes.md"), false, true), Route::Viewer);
    }

    #[test]
    fn rtf_opens_in_its_app() {
        assert_eq!(route(&kind("letter.rtf"), false, true), Route::DefaultApp);
    }

    #[test]
    fn sniffed_text_goes_to_the_viewer_only_without_a_default_app() {
        assert!(preview::sniffed_opens_in_viewer(false));
        assert!(!preview::sniffed_opens_in_viewer(true));
    }

    #[test]
    fn binaries_and_other_archives_open_in_their_app() {
        let bin = preview::detect(Path::new("tool"), b"\xcf\xfa\xed\xfe\0\0");
        assert_eq!(route(&bin, false, true), Route::DefaultApp);
        assert_eq!(route(&kind("a.tar.gz"), false, true), Route::DefaultApp);
    }
}


/// A cloud drive's top-level folder in ~/Library/CloudStorage (e.g. `GoogleDrive-me@x.com`)
/// can't hold files itself: the provider only accepts them inside its drive folder. Dropping
/// on it lands in "My Drive" (Google Drive) when that exists.
fn cloud_drive_destination(dest: PathBuf) -> PathBuf {
    let is_root = dest.parent() == Some(home().join("Library/CloudStorage").as_path());
    if is_root {
        let my_drive = dest.join("My Drive");
        if my_drive.is_dir() {
            return my_drive;
        }
    }
    dest
}

/// The error's text, with a hint when it came from a cloud drive's top-level folder (which
/// macOS refuses to write to even with Full Disk Access).
fn describe_error(e: &fs_core::FsError) -> String {
    let text = e.to_string();
    if let fs_core::FsError::PermissionDenied(p) = e {
        let cloud = home().join("Library/CloudStorage");
        if p.parent() == Some(cloud.as_path()) {
            return format!(
                "{text}\n\nThis is a cloud drive's top-level folder; its app only accepts files inside the drive folder (for Google Drive, “My Drive”). Open that folder and try again there."
            );
        }
    }
    text
}
