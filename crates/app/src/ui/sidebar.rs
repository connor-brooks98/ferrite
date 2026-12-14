//! The sidebar: a source-list NSOutlineView over `SidebarModel`.

use super::util::{display_name, home, ns, url_path};
use crate::model::{SidebarDrop, SidebarItem, SidebarModel, SidebarSection};
use fs_core::TagColor;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSButton, NSColor, NSControlTextEditingDelegate, NSDragOperation, NSDraggingInfo, NSFont,
    NSImage, NSImageView, NSLayoutConstraint, NSMenu, NSMenuItem, NSOutlineView,
    NSOutlineViewDataSource, NSOutlineViewDelegate, NSPasteboardItem, NSPasteboardTypeFileURL,
    NSPasteboardWriting, NSScrollView,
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
const LOCATIONS_KEY: &str = "sidebarLocations";
const SAVED_SEARCHES_KEY: &str = "savedSearches";
/// Pasteboard type for a sidebar row being dragged within the sidebar: "<Section>\t<index>".
/// Only this private type goes on the pasteboard, never the folder's file URL, so dragging a
/// row can't move the folder itself.
const ROW_TYPE: &str = "com.ferrite.sidebar-row";

type OnSelect = Box<dyn Fn(SidebarItem)>;
/// (paths, destination folder, allowed operations, perform) → operation shown.
type OnDrop = Box<dyn Fn(Vec<PathBuf>, PathBuf, NSDragOperation, bool) -> NSDragOperation>;
/// (paths dropped on the Trash row, perform) → operation shown.
type OnTrashDrop = Box<dyn Fn(Vec<PathBuf>, bool) -> NSDragOperation>;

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
    on_trash_drop: RefCell<Option<OnTrashDrop>>,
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

        #[unsafe(method_id(outlineView:pasteboardWriterForItem:))]
        fn pasteboard_writer(
            &self,
            _ov: &NSOutlineView,
            item: &AnyObject,
        ) -> Option<Retained<ProtocolObject<dyn NSPasteboardWriting>>> {
            self.row_writer(item)
        }

        #[unsafe(method(outlineView:validateDrop:proposedItem:proposedChildIndex:))]
        fn validate_drop(
            &self,
            ov: &NSOutlineView,
            info: &ProtocolObject<dyn NSDraggingInfo>,
            item: Option<&AnyObject>,
            index: NSInteger,
        ) -> NSDragOperation {
            self.drop_operation(ov, info, item, index)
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
    /// The drop target is the Trash row.
    fn is_trash_row(&self, item: Option<&AnyObject>) -> bool {
        item.and_then(|i| self.item_for(i))
            .is_some_and(|it| matches!(it, SidebarItem::Trash))
    }

    fn drop_folder(&self, item: Option<&AnyObject>) -> Option<PathBuf> {
        self.item_for(item?)?.path().map(Path::to_path_buf)
    }

    /// A row's section and its index within that section.
    fn position_of(&self, obj: &AnyObject) -> Option<(SidebarSection, usize)> {
        self.ivars().groups.borrow().iter().find_map(|g| {
            g.rows
                .iter()
                .position(|r| is(&r.key, obj))
                .map(|i| (g.section, i))
        })
    }

    fn section_of_group(&self, obj: &AnyObject) -> Option<SidebarSection> {
        self.ivars()
            .groups
            .borrow()
            .iter()
            .find(|g| is(&g.key, obj))
            .map(|g| g.section)
    }

    /// Rows that can be dragged within the sidebar: Favorites, Locations (not the Trash) and
    /// iCloud Drive.
    fn row_writer(&self, item: &AnyObject) -> Option<Retained<ProtocolObject<dyn NSPasteboardWriting>>> {
        let (section, i) = self.position_of(item)?;
        let row = self.ivars().model.borrow().section(section).get(i).cloned()?;
        let draggable = match section {
            SidebarSection::Favorites => true,
            SidebarSection::Locations | SidebarSection::ICloud => row.path().is_some(),
            _ => false,
        };
        if !draggable {
            return None;
        }
        let pb = NSPasteboardItem::new();
        pb.setString_forType(&ns(&format!("{section:?}\t{i}")), &ns(ROW_TYPE));
        Some(ProtocolObject::from_retained(pb))
    }

    /// Where a drop lands as (section, gap), moving a drop onto a Favorites or Locations row to
    /// the gap above it so rows can be dropped between others. None: not between rows.
    fn drop_gap(
        &self,
        ov: &NSOutlineView,
        item: Option<&AnyObject>,
        index: NSInteger,
        retarget_rows: bool,
    ) -> Option<(SidebarSection, usize)> {
        let item = item?;
        if index >= 0 {
            return Some((self.section_of_group(item)?, index as usize));
        }
        if !retarget_rows {
            return None;
        }
        let (section, i) = self.position_of(item)?;
        if !matches!(section, SidebarSection::Favorites | SidebarSection::Locations) {
            return None;
        }
        let key = self.group_key(section)?;
        // SAFETY: key is a group item of ov.
        unsafe { ov.setDropItem_dropChildIndex(Some(&key), i as NSInteger) };
        Some((section, i))
    }

    /// Plan a drop of the dragged sidebar row (`payload`) into (section, gap).
    fn plan_row(&self, payload: &str, to: SidebarSection, gap: usize) -> Option<(SidebarDrop, usize)> {
        let (sec, i) = payload.split_once('\t')?;
        let from = (section_named(sec)?, i.parse().ok()?);
        self.ivars().model.borrow().plan_row_drop(from, to, gap)
    }

    /// Apply a planned drop, save, and redraw.
    fn apply(&self, d: SidebarDrop) -> bool {
        let changed = self.ivars().model.borrow_mut().apply_drop(d);
        if changed {
            self.save_favorites();
            self.save_locations();
            self.rebuild();
        }
        changed
    }

    /// Point the drop indicator at `gap` when the plan moved it (Locations' own rows).
    fn retarget(&self, ov: &NSOutlineView, section: SidebarSection, from: usize, to: usize) {
        if from != to
            && let Some(key) = self.group_key(section)
        {
            // SAFETY: key is a group item of ov.
            unsafe { ov.setDropItem_dropChildIndex(Some(&key), to as NSInteger) };
        }
    }

    /// A sidebar row dragged between Favorites or Locations rows → reorder, or add it there.
    /// Files onto a folder/volume row → move or copy into it. Folders between Favorites or
    /// Locations rows → add them to that section.
    fn drop_operation(
        &self,
        ov: &NSOutlineView,
        info: &ProtocolObject<dyn NSDraggingInfo>,
        item: Option<&AnyObject>,
        index: NSInteger,
    ) -> NSDragOperation {
        if let Some(payload) = row_payload(info) {
            let Some((section, gap)) = self.drop_gap(ov, item, index, true) else {
                return NSDragOperation::None;
            };
            return match self.plan_row(&payload, section, gap) {
                Some((d, at)) => {
                    self.retarget(ov, section, gap, at);
                    match d {
                        SidebarDrop::MoveFavorite { .. } | SidebarDrop::MoveLocation { .. } => {
                            NSDragOperation::Move
                        }
                        _ => NSDragOperation::Copy,
                    }
                }
                None => NSDragOperation::None,
            };
        }
        if index == -1 && self.is_trash_row(item) {
            let paths = super::dragdrop::dragged_paths(info);
            return self
                .ivars()
                .on_trash_drop
                .borrow()
                .as_ref()
                .map_or(NSDragOperation::None, |cb| cb(paths, false));
        }
        if index == -1 {
            if let Some(dest) = self.drop_folder(item) {
                let paths = super::dragdrop::dragged_paths(info);
                if let Some(cb) = self.ivars().on_drop.borrow().as_ref() {
                    return cb(paths, dest, info.draggingSourceOperationMask(), false);
                }
            }
            return NSDragOperation::None;
        }
        let Some((section, gap)) = self.drop_gap(ov, item, index, false) else {
            return NSDragOperation::None;
        };
        let m = self.ivars().model.borrow();
        let plan = dropped_folders(info)
            .iter()
            .find_map(|f| m.plan_folder_drop(f, section, gap));
        drop(m);
        match plan {
            Some((_, at)) => {
                self.retarget(ov, section, gap, at);
                NSDragOperation::Link
            }
            None => NSDragOperation::None,
        }
    }

    fn accept_folders(
        &self,
        info: &ProtocolObject<dyn NSDraggingInfo>,
        item: Option<&AnyObject>,
        index: NSInteger,
    ) -> bool {
        if let Some(payload) = row_payload(info) {
            // validateDrop already moved a drop onto a row to its group and gap.
            let Some(section) = item.and_then(|i| self.section_of_group(i)) else {
                return false;
            };
            if index < 0 {
                return false;
            }
            return self
                .plan_row(&payload, section, index as usize)
                .is_some_and(|(d, _)| self.apply(d));
        }
        if index == -1 && self.is_trash_row(item) {
            let paths = super::dragdrop::dragged_paths(info);
            return self.ivars().on_trash_drop.borrow().as_ref().is_some_and(|cb| {
                cb(paths, true) != NSDragOperation::None
            });
        }
        if index == -1 {
            let Some(dest) = self.drop_folder(item) else {
                return false;
            };
            let paths = super::dragdrop::dragged_paths(info);
            return self.ivars().on_drop.borrow().as_ref().is_some_and(|cb| {
                cb(paths, dest, info.draggingSourceOperationMask(), true) != NSDragOperation::None
            });
        }
        let Some(section) = item.and_then(|i| self.section_of_group(i)) else {
            return false;
        };
        self.add_folders(section, index.max(0) as usize, dropped_folders(info))
    }

    /// Add folders to Favorites or Locations starting at `gap`, in order.
    fn add_folders(&self, section: SidebarSection, gap: usize, folders: Vec<PathBuf>) -> bool {
        let mut changed = false;
        let mut gap = gap;
        for f in folders {
            let plan = self.ivars().model.borrow().plan_folder_drop(&f, section, gap);
            if let Some((d, at)) = plan
                && self.ivars().model.borrow_mut().apply_drop(d)
            {
                changed = true;
                gap = at + 1;
            }
        }
        if changed {
            self.save_favorites();
            self.save_locations();
            self.rebuild();
        }
        changed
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
        let section = self.position_of(&obj).map(|(s, _)| s);
        let item = match self.item_for(&obj) {
            Some(SidebarItem::SavedSearch(s)) => {
                self.ivars().model.borrow_mut().remove_saved_search(&s.name);
                self.save_saved_searches();
                self.rebuild();
                return;
            }
            Some(SidebarItem::Folder(p)) if section == Some(SidebarSection::Locations) => {
                if self.ivars().model.borrow_mut().remove_location(&p) {
                    self.save_locations();
                    self.rebuild();
                }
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
        SidebarItem::Cloud { name, .. } => (name.clone(), "cloud", None),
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
            model.set_favorite_entries(&saved.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        }
        if let Some(saved) = defaults.stringArrayForKey(&ns(LOCATIONS_KEY)) {
            model.set_user_locations(saved.iter().map(|s| PathBuf::from(s.to_string())).collect());
        }
        model.set_clouds(cloud_dir().map_or_else(Vec::new, |d| crate::model::cloud_drives(&d)));
        if let Some(json) = defaults.stringForKey(&ns(SAVED_SEARCHES_KEY)) {
            model.set_saved_searches(crate::model::saved_searches_from_json(&json.to_string()));
        }
        model.set_show(super::prefs::load_sidebar_show());
        let ivars = SidebarIvars {
            model: RefCell::new(model),
            groups: RefCell::new(Vec::new()),
            outline: RefCell::new(None),
            on_select: RefCell::new(Some(on_select)),
            on_drop: RefCell::new(Some(on_drop)),
            on_trash_drop: RefCell::new(None),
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
        let row_type = ns(ROW_TYPE);
        ov.registerForDraggedTypes(&NSArray::from_slice(&[
            unsafe { NSPasteboardTypeFileURL },
            &*row_type,
        ]));
        // Rows dragged out of the sidebar go nowhere (they carry no file URL).
        ov.setDraggingSourceOperationMask_forLocal(
            NSDragOperation::Move | NSDragOperation::Copy,
            true,
        );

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
            .filter(|(s, items)| !items.is_empty() && model.section_shown(*s))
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
        let ov = self.ivars().outline.borrow().clone();
        // Keep the selected row selected across the reload (rows get new objects).
        let selected = ov.as_ref().and_then(|ov| {
            let r = ov.selectedRow();
            (r >= 0).then(|| ov.itemAtRow(r)).flatten().and_then(|o| self.item_for(&o))
        });
        *self.ivars().groups.borrow_mut() = groups;
        if let Some(ov) = ov {
            self.ivars().suppress_select.set(true);
            ov.reloadData();
            for g in self.ivars().groups.borrow().iter() {
                // SAFETY: g.key is an item of ov.
                unsafe { ov.expandItem(Some(&g.key)) };
            }
            if let Some(want) = selected {
                self.select_item_quietly(&ov, &want);
            }
            self.ivars().suppress_select.set(false);
        }
    }

    /// Settings › Sidebar changed which items show.
    pub fn apply_show(&self) {
        let show = super::prefs::load_sidebar_show();
        if self.ivars().model.borrow().show() != show {
            self.ivars().model.borrow_mut().set_show(show);
            self.rebuild();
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
        let entries = self.ivars().model.borrow().favorite_entries();
        save_strings(FAVORITES_KEY, entries.iter().map(String::as_str));
    }

    fn save_locations(&self) {
        let paths: Vec<String> = self
            .ivars()
            .model
            .borrow()
            .user_locations()
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        save_strings(LOCATIONS_KEY, paths.iter().map(String::as_str));
    }

    fn select_item_quietly(&self, ov: &NSOutlineView, want: &SidebarItem) {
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

    /// Drag the row at `from` (section, index) into the gap `gap` of section `to`, as a drop in
    /// the sidebar would (background checks). True if the sidebar changed.
    pub fn test_row_drop(&self, from: &str, index: usize, to: &str, gap: usize) -> bool {
        let Some(to) = section_named(to) else { return false };
        self.plan_row(&format!("{from}\t{index}"), to, gap)
            .is_some_and(|(d, _)| self.apply(d))
    }

    /// Drop a folder between rows of `to` (background checks), as from a file list.
    pub fn test_folder_drop(&self, to: &str, gap: usize, folder: PathBuf) -> bool {
        section_named(to).is_some_and(|s| self.add_folders(s, gap, vec![folder]))
    }

    /// Remove a row the user added (Favorites or Locations folder), as its menu item does.
    pub fn test_remove(&self, section: &str, index: usize) -> bool {
        let Some(s) = section_named(section) else { return false };
        let item = self.ivars().model.borrow().section(s).get(index).cloned();
        let changed = match (s, item) {
            (SidebarSection::Locations, Some(SidebarItem::Folder(p))) => {
                self.ivars().model.borrow_mut().remove_location(&p)
            }
            (SidebarSection::Favorites, Some(SidebarItem::Folder(_))) => {
                self.ivars().model.borrow_mut().remove_favorite(index);
                true
            }
            _ => false,
        };
        if changed {
            self.save_favorites();
            self.save_locations();
            self.rebuild();
        }
        changed
    }

    /// The section headings shown, in order (background checks).
    pub fn test_sections(&self) -> Vec<String> {
        self.ivars().groups.borrow().iter().map(|g| section_title(g.section).to_string()).collect()
    }

    /// The titles of a section's rows, in order, as drawn (background checks).
    pub fn test_titles(&self, section: &str) -> Vec<String> {
        let Some(s) = section_named(section) else { return Vec::new() };
        let Some(ov) = self.ivars().outline.borrow().clone() else { return Vec::new() };
        let Some(key) = self.group_key(s) else { return Vec::new() };
        // SAFETY: key is a group item of ov.
        let n = unsafe { ov.numberOfChildrenOfItem(Some(&key)) };
        (0..n)
            .filter_map(|i| {
                // SAFETY: i < number of children.
                let obj = unsafe { ov.child_ofItem(i, Some(&key)) }?;
                self.item_for(&obj).map(|it| describe(&it).0)
            })
            .collect()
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
        // A cloud provider's folder can come or go with its app (and some mount as volumes).
        let clouds = cloud_dir().map_or_else(Vec::new, |d| crate::model::cloud_drives(&d));
        self.ivars().model.borrow_mut().set_clouds(clouds);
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

    /// What dropping files on the Trash row does (set once by the window).
    pub fn set_on_trash_drop(&self, cb: OnTrashDrop) {
        *self.ivars().on_trash_drop.borrow_mut() = Some(cb);
    }

    /// Add `folder` to the end of Favorites (right-click ▸ Add to Favorites). False if it's
    /// already there or isn't a folder.
    pub fn add_favorite(&self, folder: &Path) -> bool {
        if !folder.is_dir() {
            return false;
        }
        let end = self.ivars().model.borrow().favorites().len();
        let added = self.ivars().model.borrow_mut().add_favorite(folder.to_path_buf(), end);
        if added {
            self.save_favorites();
            self.rebuild();
        }
        added
    }

    /// Remove `folder` from Favorites (right-click ▸ Remove from Favorites).
    pub fn remove_favorite(&self, folder: &Path) {
        let pos = self
            .ivars()
            .model
            .borrow()
            .favorites()
            .iter()
            .position(|i| matches!(i, SidebarItem::Folder(p) if p == folder));
        if let Some(i) = pos {
            self.ivars().model.borrow_mut().remove_favorite(i);
            self.save_favorites();
            self.rebuild();
        }
    }

    /// Whether `folder` is already a Favorites row.
    pub fn is_favorite(&self, folder: &Path) -> bool {
        self.ivars()
            .model
            .borrow()
            .favorites()
            .iter()
            .any(|i| matches!(i, SidebarItem::Folder(p) if p == folder))
    }

    pub fn highlight(&self, p: &Path) {
        let Some(ov) = self.ivars().outline.borrow().clone() else {
            return;
        };
        let groups = self.ivars().groups.borrow();
        let key = groups
            .iter()
            .flat_map(|g| g.rows.iter())
            .find(|r| r.item.path() == Some(p));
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

/// The sidebar row being dragged within the sidebar, if this drag is one.
fn row_payload(info: &ProtocolObject<dyn NSDraggingInfo>) -> Option<String> {
    info.draggingPasteboard()
        .stringForType(&ns(ROW_TYPE))
        .map(|s| s.to_string())
}

fn section_named(name: &str) -> Option<SidebarSection> {
    Some(match name.to_ascii_lowercase().as_str() {
        "favorites" => SidebarSection::Favorites,
        "icloud" => SidebarSection::ICloud,
        "locations" => SidebarSection::Locations,
        "network" => SidebarSection::Network,
        "savedsearches" => SidebarSection::SavedSearches,
        "tools" => SidebarSection::Tools,
        "tags" => SidebarSection::Tags,
        _ => return None,
    })
}

/// Where cloud providers keep their folders. Test runs use `FERRITE_CLOUD_DIR`, or none.
fn cloud_dir() -> Option<PathBuf> {
    if let Some(d) = super::util::test_override("FERRITE_CLOUD_DIR") {
        return Some(d);
    }
    (!super::util::background_mode()).then(|| home().join("Library/CloudStorage"))
}

fn save_strings<'a>(key: &str, items: impl Iterator<Item = &'a str>) {
    let v: Vec<Retained<NSString>> = items.map(ns).collect();
    let arr = NSArray::from_retained_slice(&v);
    // SAFETY: an NSArray of NSString is a valid property-list value.
    unsafe { super::util::defaults().setObject_forKey(Some(&arr), &ns(key)) };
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
