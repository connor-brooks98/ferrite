//! The sidebar: a source-list NSOutlineView over `SidebarModel`.

use super::util::{display_name, home, ns, url_path};
use crate::model::{SidebarItem, SidebarModel, SidebarSection};
use fs_core::TagColor;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSButton, NSColor, NSControlTextEditingDelegate, NSDragOperation, NSDraggingInfo, NSFont,
    NSImage, NSImageView, NSLayoutConstraint, NSMenu, NSMenuItem, NSOutlineView,
    NSOutlineViewDataSource, NSOutlineViewDelegate, NSPasteboardTypeFileURL, NSScrollView,
    NSTableCellView, NSTableColumn, NSTableViewStyle, NSTextField,
    NSUserInterfaceItemIdentification, NSView, NSWorkspace, NSWorkspaceDidMountNotification,
    NSWorkspaceDidUnmountNotification,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSFileManager, NSInteger, NSNotification, NSObjectProtocol,
    NSString, NSURL, NSURLVolumeIsEjectableKey, NSURLVolumeIsRemovableKey,
    NSURLVolumeLocalizedNameKey, NSVolumeEnumerationOptions,
};
use std::cell::RefCell;
use std::path::{Path, PathBuf};

const FAVORITES_KEY: &str = "favorites";
const SAVED_SEARCHES_KEY: &str = "savedSearches";

type OnSelect = Box<dyn Fn(SidebarItem)>;
/// (paths, destination folder, allowed operations, perform) → operation shown.
type OnDrop = Box<dyn Fn(Vec<PathBuf>, PathBuf, NSDragOperation, bool) -> NSDragOperation>;

struct Row {
    key: Retained<NSString>,
    item: SidebarItem,
}
struct Group {
    key: Retained<NSString>,
    section: SidebarSection,
    rows: Vec<Row>,
}

pub struct SidebarIvars {
    model: RefCell<SidebarModel>,
    groups: RefCell<Vec<Group>>,
    outline: RefCell<Option<Retained<NSOutlineView>>>,
    on_select: RefCell<Option<OnSelect>>,
    on_drop: RefCell<Option<OnDrop>>,
    suppress_select: std::cell::Cell<bool>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "FerriteSidebarController"]
    #[ivars = SidebarIvars]
    pub struct SidebarController;

    unsafe impl NSObjectProtocol for SidebarController {}
    unsafe impl NSControlTextEditingDelegate for SidebarController {}

    // Method bodies delegate to plain Rust methods below (define_class! can't take early returns).
    unsafe impl NSOutlineViewDataSource for SidebarController {
        #[unsafe(method(outlineView:numberOfChildrenOfItem:))]
        fn number_of_children(&self, _ov: &NSOutlineView, item: Option<&AnyObject>) -> NSInteger {
            self.children_count(item)
        }

        #[unsafe(method_id(outlineView:child:ofItem:))]
        fn child(&self, _ov: &NSOutlineView, index: NSInteger, item: Option<&AnyObject>) -> Retained<AnyObject> {
            self.child_at(index, item)
        }

        #[unsafe(method(outlineView:isItemExpandable:))]
        fn expandable(&self, _ov: &NSOutlineView, item: &AnyObject) -> bool {
            self.is_group_obj(item)
        }

        #[unsafe(method(outlineView:validateDrop:proposedItem:proposedChildIndex:))]
        fn validate_drop(
            &self,
            _ov: &NSOutlineView,
            info: &ProtocolObject<dyn NSDraggingInfo>,
            item: Option<&AnyObject>,
            index: NSInteger,
        ) -> NSDragOperation {
            self.drop_operation(info, item, index)
        }

        #[unsafe(method(outlineView:acceptDrop:item:childIndex:))]
        fn accept_drop(
            &self,
            _ov: &NSOutlineView,
            info: &ProtocolObject<dyn NSDraggingInfo>,
            item: Option<&AnyObject>,
            index: NSInteger,
        ) -> bool {
            self.accept_folders(info, item, index)
        }
    }

    unsafe impl NSOutlineViewDelegate for SidebarController {
        #[unsafe(method(outlineView:isGroupItem:))]
        fn is_group(&self, _ov: &NSOutlineView, item: &AnyObject) -> bool {
            self.is_group_obj(item)
        }

        #[unsafe(method(outlineView:shouldSelectItem:))]
        fn should_select(&self, _ov: &NSOutlineView, item: &AnyObject) -> bool {
            self.selectable(item)
        }

        #[unsafe(method_id(outlineView:viewForTableColumn:item:))]
        fn view_for(&self, _ov: &NSOutlineView, _col: Option<&NSTableColumn>, item: &AnyObject) -> Option<Retained<NSView>> {
            self.cell_for(item)
        }

        #[unsafe(method(outlineViewSelectionDidChange:))]
        fn selection_changed(&self, _n: &NSNotification) {
            self.did_select();
        }
    }

    impl SidebarController {
        #[unsafe(method(volumesChanged:))]
        fn volumes_changed(&self, _n: &NSNotification) {
            self.refresh_volumes();
        }

        #[unsafe(method(ejectVolume:))]
        fn eject_volume(&self, sender: &NSButton) {
            self.eject(sender);
        }

        #[unsafe(method(removeFromSidebar:))]
        fn remove_from_sidebar(&self, _sender: Option<&AnyObject>) {
            self.remove_clicked_favorite();
        }
    }
);

impl SidebarController {
    fn children_count(&self, item: Option<&AnyObject>) -> NSInteger {
        let groups = self.ivars().groups.borrow();
        match item {
            None => groups.len() as NSInteger,
            Some(i) => groups
                .iter()
                .find(|g| is(&g.key, i))
                .map_or(0, |g| g.rows.len() as NSInteger),
        }
    }

    fn child_at(&self, index: NSInteger, item: Option<&AnyObject>) -> Retained<AnyObject> {
        let groups = self.ivars().groups.borrow();
        let key = match item {
            None => groups[index as usize].key.clone(),
            Some(i) => groups.iter().find(|g| is(&g.key, i)).expect("group").rows[index as usize]
                .key
                .clone(),
        };
        key.into_super().into_super()
    }

    fn is_group_obj(&self, item: &AnyObject) -> bool {
        self.ivars()
            .groups
            .borrow()
            .iter()
            .any(|g| is(&g.key, item))
    }

    fn selectable(&self, item: &AnyObject) -> bool {
        self.item_for(item).is_some()
    }

    /// The folder a row stands for, if files can be dropped onto it.
    fn drop_folder(&self, item: Option<&AnyObject>) -> Option<PathBuf> {
        match self.item_for(item?)? {
            SidebarItem::Folder(p)
            | SidebarItem::ICloudDrive(p)
            | SidebarItem::Volume { path: p, .. } => Some(p),
            _ => None,
        }
    }

    /// Onto a folder/volume row → move or copy into it. Between Favorites rows → add a favorite.
    fn drop_operation(
        &self,
        info: &ProtocolObject<dyn NSDraggingInfo>,
        item: Option<&AnyObject>,
        index: NSInteger,
    ) -> NSDragOperation {
        if index == -1 {
            if let Some(dest) = self.drop_folder(item) {
                let paths = super::dragdrop::dragged_paths(info);
                if let Some(cb) = self.ivars().on_drop.borrow().as_ref() {
                    return cb(paths, dest, info.draggingSourceOperationMask(), false);
                }
            }
            return NSDragOperation::None;
        }
        let fav_key = self.group_key(SidebarSection::Favorites);
        let on_favorites = item.is_some_and(|i| fav_key.as_ref().is_some_and(|k| is(k, i)));
        if on_favorites && index >= 0 && !dropped_folders(info).is_empty() {
            NSDragOperation::Link
        } else {
            NSDragOperation::None
        }
    }

    fn accept_folders(
        &self,
        info: &ProtocolObject<dyn NSDraggingInfo>,
        item: Option<&AnyObject>,
        index: NSInteger,
    ) -> bool {
        if index == -1 {
            let Some(dest) = self.drop_folder(item) else {
                return false;
            };
            let paths = super::dragdrop::dragged_paths(info);
            return self.ivars().on_drop.borrow().as_ref().is_some_and(|cb| {
                cb(paths, dest, info.draggingSourceOperationMask(), true) != NSDragOperation::None
            });
        }
        let folders = dropped_folders(info);
        if folders.is_empty() {
            return false;
        }
        {
            let mut m = self.ivars().model.borrow_mut();
            for (n, f) in folders.into_iter().enumerate() {
                m.add_favorite(f, index.max(0) as usize + n);
            }
        }
        self.save_favorites();
        self.rebuild();
        true
    }

    fn cell_for(&self, item: &AnyObject) -> Option<Retained<NSView>> {
        let mtm = self.mtm();
        if let Some(section) = self
            .ivars()
            .groups
            .borrow()
            .iter()
            .find(|g| is(&g.key, item))
            .map(|g| g.section)
        {
            let label = NSTextField::labelWithString(&ns(section_title(section)), mtm);
            label.setFont(Some(&NSFont::boldSystemFontOfSize(11.0)));
            label.setTextColor(Some(&NSColor::secondaryLabelColor()));
            return Some(cell_with(mtm, None, &label, None).into_super());
        }
        let it = self.item_for(item)?;
        let (title, symbol, tint) = describe(&it);
        let label = NSTextField::labelWithString(&ns(&title), mtm);
        // A missing symbol would leave the row without an icon: fall back to a plain folder.
        let iv = NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns(symbol), None)
            .or_else(|| NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns("folder"), None))
            .map(|img| {
                let v = NSImageView::imageViewWithImage(&img, mtm);
                v.setContentTintColor(Some(&tint.unwrap_or_else(NSColor::controlAccentColor)));
                v
            });
        let eject = match &it {
            SidebarItem::Volume {
                ejectable: true,
                path,
                ..
            } => Some(self.eject_button(path)),
            _ => None,
        };
        Some(cell_with(mtm, iv.as_deref(), &label, eject.as_deref()).into_super())
    }

    fn did_select(&self) {
        if self.ivars().suppress_select.get() {
            return;
        }
        let Some(ov) = self.ivars().outline.borrow().clone() else {
            return;
        };
        let row = ov.selectedRow();
        if row < 0 {
            return;
        }
        let Some(obj) = ov.itemAtRow(row) else { return };
        if let Some(it) = self.item_for(&obj)
            && let Some(cb) = self.ivars().on_select.borrow().as_ref()
        {
            cb(it);
        }
    }

    fn eject(&self, sender: &NSButton) {
        let Some(id) = sender.identifier() else {
            return;
        };
        let url = NSURL::fileURLWithPath(&id);
        if let Err(e) = NSWorkspace::sharedWorkspace().unmountAndEjectDeviceAtURL_error(&url) {
            super::util::show_error(
                &format!("Couldn't eject “{id}”"),
                &e.localizedDescription().to_string(),
            );
        }
    }

    fn remove_clicked_favorite(&self) {
        let Some(ov) = self.ivars().outline.borrow().clone() else {
            return;
        };
        let row = ov.clickedRow();
        if row < 0 {
            return;
        }
        let Some(obj) = ov.itemAtRow(row) else { return };
        let item = match self.item_for(&obj) {
            Some(SidebarItem::SavedSearch(s)) => {
                self.ivars().model.borrow_mut().remove_saved_search(&s.name);
                self.save_saved_searches();
                self.rebuild();
                return;
            }
            Some(item @ SidebarItem::Folder(_)) => item,
            _ => return,
        };
        {
            let mut m = self.ivars().model.borrow_mut();
            if let Some(i) = m.favorites().iter().position(|x| *x == item) {
                m.remove_favorite(i);
            }
        }
        self.save_favorites();
        self.rebuild();
    }
}

fn is(key: &NSString, obj: &AnyObject) -> bool {
    std::ptr::eq(
        key as *const NSString as *const AnyObject,
        obj as *const AnyObject,
    )
}

fn section_title(s: SidebarSection) -> &'static str {
    match s {
        SidebarSection::Favorites => "Favorites",
        SidebarSection::ICloud => "iCloud",
        SidebarSection::Locations => "Locations",
        SidebarSection::Network => "Network",
        SidebarSection::SavedSearches => "Saved Searches",
        SidebarSection::Tools => "Tools",
        SidebarSection::Tags => "Tags",
    }
}

fn tag_color(c: TagColor) -> Retained<NSColor> {
    match c {
        TagColor::Red => NSColor::systemRedColor(),
        TagColor::Orange => NSColor::systemOrangeColor(),
        TagColor::Yellow => NSColor::systemYellowColor(),
        TagColor::Green => NSColor::systemGreenColor(),
        TagColor::Blue => NSColor::systemBlueColor(),
        TagColor::Purple => NSColor::systemPurpleColor(),
        TagColor::Gray | TagColor::None => NSColor::systemGrayColor(),
    }
}

/// The Trash row's symbol: SF Symbols has no "trash.full" (asking for it gave no icon at all),
/// so a Trash with items in it shows the filled can.
pub(super) fn trash_symbol(full: bool) -> &'static str {
    if full { "trash.fill" } else { "trash" }
}

/// The Trash row's symbol as the sidebar shows it now (test driver).
pub(super) fn test_trash_symbol() -> &'static str {
    describe(&SidebarItem::Trash).1
}

/// Title, SF Symbol name and optional tint for a row.
fn describe(it: &SidebarItem) -> (String, &'static str, Option<Retained<NSColor>>) {
    match it {
        SidebarItem::AirDrop => ("AirDrop".into(), "dot.radiowaves.left.and.right", None),
        SidebarItem::Recents => ("Recents".into(), "clock", None),
        SidebarItem::ICloudDrive(_) => ("iCloud Drive".into(), "icloud", None),
        SidebarItem::Volume {
            name, ejectable, ..
        } => (
            name.clone(),
            if *ejectable {
                "externaldrive"
            } else {
                "internaldrive"
            },
            None,
        ),
        SidebarItem::Tag(t) => (t.name.clone(), "circle.fill", Some(tag_color(t.color))),
        SidebarItem::SavedSearch(s) => (s.name.clone(), "magnifyingglass", None),
        SidebarItem::Tool(k) => (k.title().into(), k.symbol(), None),
        SidebarItem::Trash => (
            "Trash".into(),
            trash_symbol(super::disk_tools::trash_has_items()),
            None,
        ),
        SidebarItem::Folder(p) => {
            let h = home();
            let sym = if p == &h {
                "house"
            } else if p == Path::new("/Applications") {
                "square.grid.2x2"
            } else if p == &h.join("Desktop") {
                "menubar.dock.rectangle"
            } else if p == &h.join("Documents") {
                "doc"
            } else if p == &h.join("Downloads") {
                "arrow.down.circle"
            } else {
                "folder"
            };
            (display_name(p), sym, None)
        }
    }
}

/// A source-list cell: [icon] label [accessory].
fn cell_with(
    mtm: MainThreadMarker,
    icon: Option<&NSImageView>,
    label: &NSTextField,
    accessory: Option<&NSView>,
) -> Retained<NSTableCellView> {
    let cell = NSTableCellView::new(mtm);
    label.setTranslatesAutoresizingMaskIntoConstraints(false);
    label.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingTail);
    cell.addSubview(label);
    // SAFETY: the label is a subview of the cell.
    unsafe { cell.setTextField(Some(label)) };
    let mut cs: Vec<Retained<NSLayoutConstraint>> = vec![
        label
            .centerYAnchor()
            .constraintEqualToAnchor(&cell.centerYAnchor()),
    ];
    if let Some(iv) = icon {
        iv.setTranslatesAutoresizingMaskIntoConstraints(false);
        cell.addSubview(iv);
        // SAFETY: the image view is a subview of the cell.
        unsafe { cell.setImageView(Some(iv)) };
        cs.push(
            iv.leadingAnchor()
                .constraintEqualToAnchor_constant(&cell.leadingAnchor(), 2.0),
        );
        cs.push(
            iv.centerYAnchor()
                .constraintEqualToAnchor(&cell.centerYAnchor()),
        );
        cs.push(iv.widthAnchor().constraintEqualToConstant(18.0));
        cs.push(
            label
                .leadingAnchor()
                .constraintEqualToAnchor_constant(&iv.trailingAnchor(), 6.0),
        );
    } else {
        cs.push(
            label
                .leadingAnchor()
                .constraintEqualToAnchor_constant(&cell.leadingAnchor(), 2.0),
        );
    }
    if let Some(acc) = accessory {
        acc.setTranslatesAutoresizingMaskIntoConstraints(false);
        cell.addSubview(acc);
        cs.push(
            acc.trailingAnchor()
                .constraintEqualToAnchor_constant(&cell.trailingAnchor(), -4.0),
        );
        cs.push(
            acc.centerYAnchor()
                .constraintEqualToAnchor(&cell.centerYAnchor()),
        );
        cs.push(
            label
                .trailingAnchor()
                .constraintLessThanOrEqualToAnchor_constant(&acc.leadingAnchor(), -4.0),
        );
    } else {
        cs.push(
            label
                .trailingAnchor()
                .constraintLessThanOrEqualToAnchor_constant(&cell.trailingAnchor(), -4.0),
        );
    }
    NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&cs));
    cell
}

/// Folder paths on a drag's pasteboard (files are ignored, as in Finder's sidebar).
fn dropped_folders(info: &ProtocolObject<dyn NSDraggingInfo>) -> Vec<PathBuf> {
    super::dragdrop::dragged_paths(info)
        .into_iter()
        .filter(|p| p.is_dir())
        .collect()
}

impl SidebarController {
    pub fn new(mtm: MainThreadMarker, on_select: OnSelect, on_drop: OnDrop) -> Retained<Self> {
        let mut model = SidebarModel::default_for(&home());
        let defaults = super::util::defaults();
        if let Some(saved) = defaults.stringArrayForKey(&ns(FAVORITES_KEY)) {
            model
                .set_favorite_folders(saved.iter().map(|s| PathBuf::from(s.to_string())).collect());
        }
        if let Some(json) = defaults.stringForKey(&ns(SAVED_SEARCHES_KEY)) {
            model.set_saved_searches(crate::model::saved_searches_from_json(&json.to_string()));
        }
        let ivars = SidebarIvars {
            model: RefCell::new(model),
            groups: RefCell::new(Vec::new()),
            outline: RefCell::new(None),
            on_select: RefCell::new(Some(on_select)),
            on_drop: RefCell::new(Some(on_drop)),
            suppress_select: std::cell::Cell::new(false),
        };
        let this = Self::alloc(mtm).set_ivars(ivars);
        // SAFETY: NSObject's init has this signature.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.refresh_volumes_model();
        this
    }

    /// Build the scroll view + outline view and start listening for mounts.
    pub fn make_view(&self) -> Retained<NSScrollView> {
        let mtm = self.mtm();
        let ov = NSOutlineView::new(mtm);
        ov.setStyle(NSTableViewStyle::SourceList);
        ov.setHeaderView(None);
        ov.setFloatsGroupRows(false);
        ov.setRowSizeStyle(objc2_app_kit::NSTableViewRowSizeStyle::Default);
        let col = NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), &ns("main"));
        ov.addTableColumn(&col);
        // SAFETY: col was added to ov above.
        unsafe { ov.setOutlineTableColumn(Some(&col)) };
        // SAFETY: we keep self alive for as long as the outline view (owned by the window controller).
        unsafe {
            ov.setDataSource(Some(ProtocolObject::from_ref(self)));
            ov.setDelegate(Some(ProtocolObject::from_ref(self)));
        }
        // SAFETY: NSPasteboardTypeFileURL is a valid constant.
        ov.registerForDraggedTypes(&NSArray::from_slice(&[unsafe { NSPasteboardTypeFileURL }]));

        let menu = NSMenu::new(mtm);
        // SAFETY: plain menu item construction.
        let remove = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &ns("Remove from Sidebar"),
                Some(sel!(removeFromSidebar:)),
                &ns(""),
            )
        };
        // SAFETY: self outlives the menu (both owned by the window).
        unsafe { remove.setTarget(Some(self)) };
        menu.addItem(&remove);
        // SAFETY: standard context menu.
        unsafe { ov.setMenu(Some(&menu)) };

        let scroll = NSScrollView::new(mtm);
        scroll.setDocumentView(Some(&ov));
        scroll.setHasVerticalScroller(true);
        scroll.setDrawsBackground(false);
        *self.ivars().outline.borrow_mut() = Some(ov);
        self.rebuild();

        let nc = NSWorkspace::sharedWorkspace().notificationCenter();
        // SAFETY: the selector exists on self; the observer is removed when the app exits.
        unsafe {
            nc.addObserver_selector_name_object(
                self,
                sel!(volumesChanged:),
                Some(NSWorkspaceDidMountNotification),
                None,
            );
            nc.addObserver_selector_name_object(
                self,
                sel!(volumesChanged:),
                Some(NSWorkspaceDidUnmountNotification),
                None,
            );
        }
        scroll
    }

    fn group_key(&self, s: SidebarSection) -> Option<Retained<NSString>> {
        self.ivars()
            .groups
            .borrow()
            .iter()
            .find(|g| g.section == s)
            .map(|g| g.key.clone())
    }

    fn item_for(&self, obj: &AnyObject) -> Option<SidebarItem> {
        self.ivars()
            .groups
            .borrow()
            .iter()
            .flat_map(|g| g.rows.iter())
            .find(|r| is(&r.key, obj))
            .map(|r| r.item.clone())
    }

    /// Rebuild row objects from the model and reload, keeping groups expanded.
    fn rebuild(&self) {
        let model = self.ivars().model.borrow();
        let groups: Vec<Group> = model
            .sections()
            .iter()
            .filter(|(_, items)| !items.is_empty())
            .map(|(s, items)| Group {
                key: ns(&format!("group:{s:?}")),
                section: *s,
                rows: items
                    .iter()
                    .map(|it| Row {
                        key: ns(&format!("{it:?}")),
                        item: it.clone(),
                    })
                    .collect(),
            })
            .collect();
        drop(model);
        *self.ivars().groups.borrow_mut() = groups;
        if let Some(ov) = self.ivars().outline.borrow().clone() {
            self.ivars().suppress_select.set(true);
            ov.reloadData();
            for g in self.ivars().groups.borrow().iter() {
                // SAFETY: g.key is an item of ov.
                unsafe { ov.expandItem(Some(&g.key)) };
            }
            self.ivars().suppress_select.set(false);
        }
    }

    /// Keep a search in the sidebar (same name replaces it).
    pub fn add_saved_search(&self, s: crate::model::SavedSearch) {
        self.ivars().model.borrow_mut().add_saved_search(s);
        self.save_saved_searches();
        self.rebuild();
    }

    fn save_saved_searches(&self) {
        let json =
            crate::model::saved_searches_to_json(&self.ivars().model.borrow().saved_searches());
        // SAFETY: an NSString is a valid property-list value.
        unsafe {
            super::util::defaults()
                .setObject_forKey(Some(&ns(&json)), &ns(SAVED_SEARCHES_KEY))
        };
    }

    /// Select a row by its item (for background checks), as a click would.
    pub fn test_select_item(&self, want: &SidebarItem) {
        let Some(ov) = self.ivars().outline.borrow().clone() else {
            return;
        };
        let key = self
            .ivars()
            .groups
            .borrow()
            .iter()
            .flat_map(|g| g.rows.iter())
            .find(|r| &r.item == want)
            .map(|r| r.key.clone());
        if let Some(k) = key {
            // SAFETY: k is an item of ov.
            let row = unsafe { ov.rowForItem(Some(&k)) };
            if row >= 0 {
                ov.selectRowIndexes_byExtendingSelection(
                    &objc2_foundation::NSIndexSet::indexSetWithIndex(row as usize),
                    false,
                );
            }
        }
    }

    pub fn saved_searches(&self) -> Vec<crate::model::SavedSearch> {
        self.ivars().model.borrow().saved_searches()
    }

    fn save_favorites(&self) {
        let paths: Vec<Retained<NSString>> = self
            .ivars()
            .model
            .borrow()
            .favorite_folders()
            .iter()
            .map(|p| ns(&p.to_string_lossy()))
            .collect();
        let arr = NSArray::from_retained_slice(&paths);
        // SAFETY: an NSArray of NSString is a valid property-list value.
        unsafe {
            super::util::defaults().setObject_forKey(Some(&arr), &ns(FAVORITES_KEY))
        };
    }

    fn refresh_volumes_model(&self) {
        let fm = NSFileManager::defaultManager();
        // SAFETY: these are valid NSURL resource keys.
        let keys = unsafe {
            NSArray::from_slice(&[
                NSURLVolumeLocalizedNameKey,
                NSURLVolumeIsEjectableKey,
                NSURLVolumeIsRemovableKey,
            ])
        };
        let urls = fm.mountedVolumeURLsIncludingResourceValuesForKeys_options(
            Some(&keys),
            NSVolumeEnumerationOptions::SkipHiddenVolumes,
        );
        let mut vols = Vec::new();
        for u in urls.iter().flat_map(|a| a.iter()) {
            let Some(path) = url_path(&u) else { continue };
            let name = resource_string(&u, unsafe { NSURLVolumeLocalizedNameKey })
                .unwrap_or_else(|| display_name(&path));
            let ejectable = resource_bool(&u, unsafe { NSURLVolumeIsEjectableKey })
                || resource_bool(&u, unsafe { NSURLVolumeIsRemovableKey });
            vols.push(SidebarItem::Volume {
                path,
                name,
                ejectable,
            });
        }
        self.ivars().model.borrow_mut().set_volumes(vols);
    }

    fn refresh_volumes(&self) {
        self.refresh_volumes_model();
        self.rebuild();
    }

    fn eject_button(&self, path: &Path) -> Retained<NSView> {
        let mtm = self.mtm();
        let img = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            &ns("eject"),
            Some(&ns("Eject")),
        )
        .expect("eject symbol");
        // SAFETY: target outlives the button (both owned by this sidebar).
        let b = unsafe {
            NSButton::buttonWithImage_target_action(&img, Some(self), Some(sel!(ejectVolume:)), mtm)
        };
        b.setBordered(false);
        b.setIdentifier(Some(&ns(&path.to_string_lossy())));
        b.into_super().into_super()
    }

    /// Highlight the row matching `p` (if any) without triggering navigation.
    /// Redraw the rows (e.g. the Trash icon after something was trashed or the Trash emptied).
    pub fn refresh(&self) {
        self.rebuild();
    }

    pub fn highlight(&self, p: &Path) {
        let Some(ov) = self.ivars().outline.borrow().clone() else {
            return;
        };
        let groups = self.ivars().groups.borrow();
        let key = groups
            .iter()
            .flat_map(|g| g.rows.iter())
            .find(|r| match &r.item {
                SidebarItem::Folder(f) | SidebarItem::ICloudDrive(f) => f == p,
                SidebarItem::Volume { path, .. } => path == p,
                _ => false,
            });
        self.ivars().suppress_select.set(true);
        match key {
            Some(r) => {
                // SAFETY: r.key is an item of ov.
                let row = unsafe { ov.rowForItem(Some(&r.key)) };
                if row >= 0 {
                    ov.selectRowIndexes_byExtendingSelection(
                        &objc2_foundation::NSIndexSet::indexSetWithIndex(row as usize),
                        false,
                    );
                }
            }
            // SAFETY: plain deselect.
            None => unsafe { ov.deselectAll(None) },
        }
        self.ivars().suppress_select.set(false);
    }
}

fn resource_value(u: &NSURL, key: &NSString) -> Option<Retained<AnyObject>> {
    let mut out: Option<Retained<AnyObject>> = None;
    // SAFETY: valid resource key.
    unsafe { u.getResourceValue_forKey_error(&mut out, key) }.ok()?;
    out
}
fn resource_string(u: &NSURL, key: &NSString) -> Option<String> {
    resource_value(u, key)?
        .downcast::<NSString>()
        .ok()
        .map(|s| s.to_string())
}
fn resource_bool(u: &NSURL, key: &NSString) -> bool {
    resource_value(u, key)
        .and_then(|v| v.downcast::<objc2_foundation::NSNumber>().ok())
        .is_some_and(|n| n.boolValue())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ToolKind;

    fn exists(symbol: &str) -> bool {
        NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns(symbol), None).is_some()
    }

    #[test]
    fn trash_has_a_real_symbol_whether_empty_or_full() {
        assert!(exists(trash_symbol(false)), "{}", trash_symbol(false));
        assert!(exists(trash_symbol(true)), "{}", trash_symbol(true));
        assert_ne!(trash_symbol(false), trash_symbol(true));
    }

    #[test]
    fn every_sidebar_row_symbol_exists() {
        let h = home();
        let mut items = vec![
            SidebarItem::AirDrop,
            SidebarItem::Recents,
            SidebarItem::Trash,
            SidebarItem::Folder(h.clone()),
            SidebarItem::Folder(PathBuf::from("/Applications")),
            SidebarItem::Folder(h.join("Desktop")),
            SidebarItem::Folder(h.join("Documents")),
            SidebarItem::Folder(h.join("Downloads")),
            SidebarItem::Folder(h.join("Elsewhere")),
        ];
        for k in [ToolKind::FreeUpSpace, ToolKind::LargeFiles, ToolKind::Duplicates, ToolKind::TidyDownloads] {
            items.push(SidebarItem::Tool(k));
        }
        for it in &items {
            let (_, symbol, _) = describe(it);
            assert!(exists(symbol), "{it:?} → {symbol}");
        }
        for s in ["externaldrive", "internaldrive", "circle.fill", "magnifyingglass", "icloud", "eject"] {
            assert!(exists(s), "{s}");
        }
    }
}
