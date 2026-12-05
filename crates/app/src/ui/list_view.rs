//! List view: an NSOutlineView with Finder's columns. Folders expand in place (loaded lazily,
//! off the main thread). Rows are tagged NSNumbers holding a node id, so they're free to create
//! and keep their identity across reloads.

use super::cell_render::{cloud_badge, format_date, format_size, icon_for, kind_name, tag_dots};
use super::content::{ContentCallbacks, ContentView, in_background};
use super::util::ns;
use fs_core::{Entry, ListOptions, SortKey, list_dir, read_tags, sort_entries};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, ProtocolObject};
use objc2::{ClassType, DefinedClass, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSControlTextEditingDelegate, NSImageView, NSLayoutConstraint, NSLineBreakMode, NSMenu,
    NSMenuItem, NSOutlineView, NSOutlineViewDataSource, NSOutlineViewDelegate, NSScrollView,
    NSTableCellView, NSTableColumn, NSTableViewColumnAutoresizingStyle, NSTableViewStyle,
    NSTextField, NSUserInterfaceItemIdentification, NSView,
};
use objc2_app_kit::{NSDraggingInfo, NSTextFieldDelegate};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSInteger, NSNotification, NSNumber, NSObjectProtocol,
    NSSortDescriptor, NSString,
};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

struct Node {
    entry: Entry,
    /// None = not loaded yet; Some(empty) = loaded, no children.
    children: Option<Vec<u64>>,
    tags: Option<Vec<fs_core::Tag>>,
}

#[derive(Default)]
struct Tree {
    nodes: HashMap<u64, Node>,
    roots: Vec<u64>,
    /// Stable id per path for the window's lifetime (expansion and selection survive reloads).
    ids: crate::model::IdMap,
    show_hidden: bool,
    sort: (SortKey, bool),
}

impl Tree {
    fn add(&mut self, entries: impl IntoIterator<Item = Entry>) -> Vec<u64> {
        entries
            .into_iter()
            .map(|e| {
                let id = self.ids.id_for(&e.path);
                self.nodes.insert(
                    id,
                    Node {
                        entry: e,
                        children: None,
                        tags: None,
                    },
                );
                id
            })
            .collect()
    }
}

const COLUMNS: &[(&str, &str, f64, bool)] = &[
    // id, title, width, visible by default
    ("name", "Name", 320.0, true),
    ("location", "Location", 220.0, false),
    ("modified", "Date Modified", 180.0, true),
    ("size", "Size", 80.0, true),
    ("kind", "Kind", 150.0, true),
    ("added", "Date Added", 180.0, false),
    ("created", "Date Created", 180.0, false),
];

fn sort_key_for(col: &str) -> SortKey {
    match col {
        "modified" => SortKey::Modified,
        "size" => SortKey::Size,
        "kind" => SortKey::Kind,
        "added" => SortKey::Added,
        "created" => SortKey::Created,
        _ => SortKey::Name,
    }
}
fn col_for(k: SortKey) -> &'static str {
    match k {
        SortKey::Modified => "modified",
        SortKey::Size => "size",
        SortKey::Kind => "kind",
        SortKey::Added => "added",
        SortKey::Created => "created",
        SortKey::Name => "name",
    }
}

pub struct ListIvars {
    tree: RefCell<Tree>,
    outline: RefCell<Option<Retained<NSOutlineView>>>,
    scroll: RefCell<Option<Retained<NSScrollView>>>,
    callbacks: ContentCallbacks,
    applying_sort: Cell<bool>,
    /// The item being renamed inline, if any.
    renaming: RefCell<Option<PathBuf>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "FerriteListController"]
    #[ivars = ListIvars]
    pub struct ListController;

    unsafe impl NSObjectProtocol for ListController {}
    unsafe impl NSTextFieldDelegate for ListController {}

    unsafe impl NSControlTextEditingDelegate for ListController {
        #[unsafe(method(controlTextDidEndEditing:))]
        fn text_did_end(&self, n: &NSNotification) {
            self.finish_rename(n);
        }
    }

    unsafe impl NSOutlineViewDataSource for ListController {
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
            self.is_expandable(item)
        }

        #[unsafe(method(outlineView:sortDescriptorsDidChange:))]
        fn sort_changed(&self, ov: &NSOutlineView, _old: &NSArray<NSSortDescriptor>) {
            self.on_sort_descriptors(ov);
        }

        #[unsafe(method(outlineView:validateDrop:proposedItem:proposedChildIndex:))]
        fn validate_drop(
            &self,
            ov: &NSOutlineView,
            info: &ProtocolObject<dyn objc2_app_kit::NSDraggingInfo>,
            item: Option<&AnyObject>,
            index: NSInteger,
        ) -> objc2_app_kit::NSDragOperation {
            self.drop_into(ov, info, item, index, false)
        }

        #[unsafe(method(outlineView:acceptDrop:item:childIndex:))]
        fn accept_drop(
            &self,
            ov: &NSOutlineView,
            info: &ProtocolObject<dyn objc2_app_kit::NSDraggingInfo>,
            item: Option<&AnyObject>,
            index: NSInteger,
        ) -> bool {
            self.drop_into(ov, info, item, index, true) != objc2_app_kit::NSDragOperation::None
        }

        #[unsafe(method_id(outlineView:pasteboardWriterForItem:))]
        fn pasteboard_writer(&self, _ov: &NSOutlineView, item: &AnyObject) -> Option<Retained<ProtocolObject<dyn objc2_app_kit::NSPasteboardWriting>>> {
            self.writer_for(item)
        }
    }

    unsafe impl NSOutlineViewDelegate for ListController {
        #[unsafe(method_id(outlineView:viewForTableColumn:item:))]
        fn view_for(&self, ov: &NSOutlineView, col: Option<&NSTableColumn>, item: &AnyObject) -> Option<Retained<NSView>> {
            self.cell_for(ov, col, item)
        }

        #[unsafe(method(outlineViewSelectionDidChange:))]
        fn selection_changed(&self, _n: &NSNotification) {
            (self.ivars().callbacks.selection_changed)();
        }
    }

    impl ListController {
        #[unsafe(method(doubleClicked:))]
        fn double_clicked(&self, _sender: Option<&AnyObject>) {
            self.open_clicked();
        }

        #[unsafe(method(toggleColumn:))]
        fn toggle_column(&self, sender: &NSMenuItem) {
            self.toggle_column_for(sender);
        }
    }
);

fn node_id(obj: &AnyObject) -> Option<u64> {
    obj.downcast_ref::<NSNumber>()
        .map(|n| n.unsignedLongLongValue())
}
fn item_obj(id: u64) -> Retained<AnyObject> {
    NSNumber::new_u64(id).into_super().into_super().into()
}

impl ListController {
    pub fn new(mtm: MainThreadMarker, callbacks: ContentCallbacks) -> Retained<Self> {
        let ivars = ListIvars {
            tree: RefCell::new(Tree {
                sort: (SortKey::Name, true),
                ..Default::default()
            }),
            outline: RefCell::new(None),
            scroll: RefCell::new(None),
            callbacks,
            applying_sort: Cell::new(false),
            renaming: RefCell::new(None),
        };
        let this = Self::alloc(mtm).set_ivars(ivars);
        // SAFETY: NSObject's init has this signature.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.build();
        this
    }

    fn build(&self) {
        let mtm = self.mtm();
        let ov = NSOutlineView::new(mtm);
        ov.setStyle(NSTableViewStyle::Inset);
        ov.setUsesAlternatingRowBackgroundColors(true);
        ov.setAllowsMultipleSelection(true);
        ov.setAllowsColumnReordering(true);
        ov.setColumnAutoresizingStyle(
            NSTableViewColumnAutoresizingStyle::FirstColumnOnlyAutoresizingStyle,
        );
        // Background runs never touch the owner's saved column layout.
        if !super::util::background_mode() {
            ov.setAutosaveName(Some(&ns("FerriteList")));
            ov.setAutosaveTableColumns(true);
        }
        let header_menu = NSMenu::new(mtm);
        for (id, title, width, visible) in COLUMNS {
            let col = NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), &ns(id));
            col.setTitle(&ns(title));
            col.setWidth(*width);
            col.setMinWidth(60.0);
            col.setHidden(!visible);
            let ascending = *id == "name" || *id == "kind";
            let proto = NSSortDescriptor::sortDescriptorWithKey_ascending(Some(&ns(id)), ascending);
            col.setSortDescriptorPrototype(Some(&proto));
            ov.addTableColumn(&col);
            if *id == "name" {
                // SAFETY: col was just added to ov.
                unsafe { ov.setOutlineTableColumn(Some(&col)) };
                continue; // Name can't be hidden
            }
            if *id == "location" {
                continue; // shown only while searching
            }
            // SAFETY: plain menu item construction.
            let mi = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    &ns(title),
                    Some(sel!(toggleColumn:)),
                    &ns(""),
                )
            };
            // SAFETY: self outlives the header menu (both owned by the window).
            unsafe { mi.setTarget(Some(self)) };
            // SAFETY: an NSString is a valid represented object.
            unsafe { mi.setRepresentedObject(Some(&ns(id))) };
            mi.setState(if *visible { 1 } else { 0 });
            header_menu.addItem(&mi);
        }
        if let Some(h) = ov.headerView() {
            // SAFETY: standard header context menu.
            unsafe { h.setMenu(Some(&header_menu)) };
        }
        // SAFETY: self is kept alive by the window controller as long as ov.
        unsafe {
            ov.setDataSource(Some(ProtocolObject::from_ref(self)));
            ov.setDelegate(Some(ProtocolObject::from_ref(self)));
            ov.setTarget(Some(self));
        }
        // SAFETY: doubleClicked: is implemented by the target (self).
        unsafe { ov.setDoubleAction(Some(sel!(doubleClicked:))) };
        // Drag out to other windows and apps as file URLs: copy, move, link.
        ov.setDraggingSourceOperationMask_forLocal(objc2_app_kit::NSDragOperation::Every, true);
        ov.setDraggingSourceOperationMask_forLocal(objc2_app_kit::NSDragOperation::Every, false);
        // SAFETY: NSPasteboardTypeFileURL is a valid constant.
        ov.registerForDraggedTypes(&NSArray::from_slice(&[unsafe {
            objc2_app_kit::NSPasteboardTypeFileURL
        }]));

        let scroll = NSScrollView::new(mtm);
        scroll.setDocumentView(Some(&ov));
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        *self.ivars().outline.borrow_mut() = Some(ov);
        *self.ivars().scroll.borrow_mut() = Some(scroll);
    }

    pub fn outline(&self) -> Retained<NSOutlineView> {
        self.ivars().outline.borrow().clone().expect("built")
    }

    fn children_count(&self, item: Option<&AnyObject>) -> NSInteger {
        let tree = self.ivars().tree.borrow();
        match item.and_then(node_id) {
            None => tree.roots.len() as NSInteger,
            Some(id) => match tree.nodes.get(&id).and_then(|n| n.children.as_ref()) {
                Some(c) => c.len() as NSInteger,
                None => {
                    drop(tree);
                    self.load_children(id);
                    0
                }
            },
        }
    }

    fn child_at(&self, index: NSInteger, item: Option<&AnyObject>) -> Retained<AnyObject> {
        let tree = self.ivars().tree.borrow();
        let id = match item.and_then(node_id) {
            None => tree.roots[index as usize],
            Some(p) => tree.nodes[&p].children.as_ref().expect("loaded")[index as usize],
        };
        item_obj(id)
    }

    fn is_expandable(&self, item: &AnyObject) -> bool {
        let tree = self.ivars().tree.borrow();
        node_id(item)
            .and_then(|id| tree.nodes.get(&id))
            .is_some_and(|n| n.entry.flags.is_dir() && !n.entry.flags.is_package())
    }

    /// Load a folder's children in the background, then show them under its row.
    fn load_children(&self, id: u64) {
        let (path, opts) = {
            let mut tree = self.ivars().tree.borrow_mut();
            let show_hidden = tree.show_hidden;
            let Some(n) = tree.nodes.get_mut(&id) else {
                return;
            };
            n.children = Some(Vec::new()); // mark as loading so we don't start twice
            (n.entry.path.clone(), ListOptions { show_hidden })
        };
        let weak = objc2::rc::Weak::from_retained(&self.retain());
        in_background(
            move || list_dir(&path, &opts),
            move |result| {
                let Some(me) = weak.load() else { return };
                let mut entries = result.unwrap_or_default();
                {
                    let mut tree = me.ivars().tree.borrow_mut();
                    let (k, asc) = tree.sort;
                    sort_entries(&mut entries, k, asc);
                    let ids = tree.add(entries);
                    if let Some(n) = tree.nodes.get_mut(&id) {
                        n.children = Some(ids);
                    }
                }
                let ov = me.outline();
                // SAFETY: the item is a row object of ov.
                unsafe { ov.reloadItem_reloadChildren(Some(&item_obj(id)), true) };
            },
        );
    }

    fn on_sort_descriptors(&self, ov: &NSOutlineView) {
        if self.ivars().applying_sort.get() {
            return;
        }
        let descs = ov.sortDescriptors();
        let Some(d) = descs.firstObject() else { return };
        let key = d.key().map(|k| k.to_string()).unwrap_or_default();
        (self.ivars().callbacks.sort)(sort_key_for(&key), d.ascending());
    }

    /// Drop onto a folder row → into that folder; anywhere else → into the shown folder.
    fn drop_into(
        &self,
        ov: &NSOutlineView,
        info: &ProtocolObject<dyn objc2_app_kit::NSDraggingInfo>,
        item: Option<&AnyObject>,
        index: NSInteger,
        perform: bool,
    ) -> objc2_app_kit::NSDragOperation {
        let folder = {
            let tree = self.ivars().tree.borrow();
            item.and_then(node_id)
                .and_then(|id| tree.nodes.get(&id))
                .filter(|n| index == -1 && n.entry.flags.is_dir() && !n.entry.flags.is_package())
                .map(|n| n.entry.path.clone())
        };
        if folder.is_none() && !perform {
            // Highlight the whole table: the drop goes into the folder being shown.
            // SAFETY: nil item and -1 index mean "the whole view".
            unsafe { ov.setDropItem_dropChildIndex(None, -1) };
        }
        let paths = super::dragdrop::dragged_paths(info);
        (self.ivars().callbacks.drop)(paths, folder, info.draggingSourceOperationMask(), perform)
    }

    fn finish_rename(&self, n: &NSNotification) {
        let Some(old) = self.ivars().renaming.borrow_mut().take() else {
            return;
        };
        let Some(tf) = n.object().and_then(|o| o.downcast::<NSTextField>().ok()) else {
            return;
        };
        tf.setEditable(false);
        let new_name = tf.stringValue().to_string();
        let old_name = old
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.focus();
        if new_name.trim().is_empty() || new_name == old_name {
            tf.setStringValue(&ns(&super::util::display_name(&old)));
            return;
        }
        (self.ivars().callbacks.rename)(old, new_name);
    }

    fn writer_for(
        &self,
        item: &AnyObject,
    ) -> Option<Retained<ProtocolObject<dyn objc2_app_kit::NSPasteboardWriting>>> {
        let tree = self.ivars().tree.borrow();
        let path = tree.nodes.get(&node_id(item)?)?.entry.path.clone();
        Some(ProtocolObject::from_retained(super::util::file_url(&path)))
    }

    fn open_clicked(&self) {
        let ov = self.outline();
        if ov.clickedRow() < 0 {
            return;
        }
        (self.ivars().callbacks.open)(self.selection());
    }

    fn toggle_column_for(&self, sender: &NSMenuItem) {
        let Some(id) = sender
            .representedObject()
            .and_then(|o| o.downcast::<NSString>().ok())
        else {
            return;
        };
        let ov = self.outline();
        if let Some(col) = ov.tableColumnWithIdentifier(&id) {
            let hide = !col.isHidden();
            col.setHidden(hide);
            sender.setState(if hide { 0 } else { 1 });
        }
    }

    fn cell_for(
        &self,
        ov: &NSOutlineView,
        col: Option<&NSTableColumn>,
        item: &AnyObject,
    ) -> Option<Retained<NSView>> {
        let mtm = self.mtm();
        let col_id = col?.identifier().to_string();
        let id = node_id(item)?;
        let mut tree = self.ivars().tree.borrow_mut();
        let node = tree.nodes.get_mut(&id)?;
        let e = &node.entry;
        if col_id != "name" {
            let text = match col_id.as_str() {
                "modified" => format_date(e.modified),
                "size" => format_size(e),
                "kind" => kind_name(e),
                "added" => e.added.map(format_date).unwrap_or_default(),
                "created" => format_date(e.created),
                "location" => super::results::location_text(&e.path),
                _ => String::new(),
            };
            let reuse = ns(&format!("text.{col_id}"));
            let cell = reusable_text_cell(ov, &reuse, mtm);
            // SAFETY: reading the cell's own outlet.
            if let Some(tf) = unsafe { cell.textField() } {
                tf.setStringValue(&ns(&text));
                if col_id == "location" {
                    // Keep both ends of the path visible: "/Users/me/…/Projects/site".
                    tf.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingMiddle);
                    tf.setToolTip(Some(&ns(&text)));
                }
            }
            return Some(cell.into_super());
        }
        let tags = node
            .tags
            .get_or_insert_with(|| read_tags(&node.entry.path))
            .clone();
        let e = &node.entry;
        let cell = reusable_name_cell(ov, mtm);
        // SAFETY: reading the cell's own outlets.
        if let Some(tf) = unsafe { cell.textField() } {
            // Finder's display name: hides extensions marked hidden (e.g. "Safari" for Safari.app).
            tf.setStringValue(&ns(&super::util::display_name(&e.path)));
        }
        if let Some(iv) = unsafe { cell.imageView() } {
            iv.setImage(Some(&icon_for(e, 16.0)));
        }
        let subviews = cell.subviews();
        for v in subviews.iter() {
            let ident = v.identifier().map(|s| s.to_string()).unwrap_or_default();
            if ident == "tags" {
                if let Ok(tf) = v.downcast::<NSTextField>() {
                    tf.setAttributedStringValue(&tag_dots(&tags));
                }
            } else if ident == "cloud" {
                v.setHidden(!e.flags.is_dataless());
            }
        }
        Some(cell.into_super())
    }

    /// Paths of selected rows, in row order.
    pub fn selected_paths(&self) -> Vec<PathBuf> {
        let ov = self.outline();
        let rows = ov.selectedRowIndexes();
        let tree = self.ivars().tree.borrow();
        let mut out = Vec::new();
        let mut i = rows.firstIndex();
        while i != objc2_foundation::NSNotFound as usize {
            if let Some(obj) = ov.itemAtRow(i as NSInteger)
                && let Some(n) = node_id(&obj).and_then(|id| tree.nodes.get(&id))
            {
                out.push(n.entry.path.clone());
            }
            i = rows.indexGreaterThanIndex(i);
        }
        out
    }

    /// Select the rows for `paths` (O(rows), not O(rows × paths)); optionally scroll to the first.
    fn select_rows(&self, paths: &[PathBuf], scroll: bool) {
        let ov = self.outline();
        let set = objc2_foundation::NSMutableIndexSet::new();
        let wanted: std::collections::HashSet<&std::path::Path> =
            paths.iter().map(|p| p.as_path()).collect();
        if !wanted.is_empty() {
            // Map each wanted path to its actual row; expanded folders shift rows down.
            let tree = self.ivars().tree.borrow();
            for (id, node) in tree.nodes.iter() {
                if wanted.contains(node.entry.path.as_path()) {
                    // SAFETY: the item is a row object of ov (or not shown, giving -1).
                    let row = unsafe { ov.rowForItem(Some(&item_obj(*id))) };
                    if row >= 0 {
                        set.addIndex(row as usize);
                    }
                }
            }
        }
        ov.selectRowIndexes_byExtendingSelection(&set, false);
        let first = set.firstIndex();
        if scroll && first != objc2_foundation::NSNotFound as usize {
            ov.scrollRowToVisible(first as NSInteger);
        }
    }

    /// Test hook: behave exactly as if the user clicked a column header.
    pub fn test_header_click(&self, col: &str, ascending: bool) {
        let d = NSSortDescriptor::sortDescriptorWithKey_ascending(Some(&ns(col)), ascending);
        self.outline()
            .setSortDescriptors(&NSArray::from_retained_slice(&[d])); // fires sortDescriptorsDidChange
    }

    /// Test hook: click the disclosure triangle of the top-level row named `name`.
    pub fn test_expand(&self, name: &str) {
        let id = {
            let tree = self.ivars().tree.borrow();
            tree.roots
                .iter()
                .copied()
                .find(|id| tree.nodes[id].entry.name == name)
        };
        if let Some(id) = id {
            // SAFETY: the item is a row object of the outline view.
            unsafe { self.outline().expandItem(Some(&item_obj(id))) };
        }
    }

    /// Names of all rows currently in the table (expanded children included), in order.
    /// (name, size in bytes as shown) per row, for background checks.
    pub fn row_sizes(&self) -> Vec<(String, u64)> {
        let ov = self.outline();
        let tree = self.ivars().tree.borrow();
        (0..ov.numberOfRows())
            .filter_map(|r| ov.itemAtRow(r))
            .filter_map(|o| {
                node_id(&o)
                    .and_then(|id| tree.nodes.get(&id))
                    .map(|n| (n.entry.name.clone(), n.entry.size))
            })
            .collect()
    }

    pub fn row_names(&self) -> Vec<String> {
        let ov = self.outline();
        let tree = self.ivars().tree.borrow();
        (0..ov.numberOfRows())
            .filter_map(|r| ov.itemAtRow(r))
            .filter_map(|o| {
                node_id(&o)
                    .and_then(|id| tree.nodes.get(&id))
                    .map(|n| n.entry.name.clone())
            })
            .collect()
    }

    /// Results mode: show the Location column (hidden again for folders).
    pub fn set_search_mode(&self, on: bool) {
        let ov = self.outline();
        if let Some(col) = ov.tableColumnWithIdentifier(&ns("location")) {
            // Name (the first column) absorbs width changes, so give Location only what Name can
            // spare before showing it; otherwise names get squeezed to "bi…df".
            if let (true, true, Some(name)) = (
                on,
                col.isHidden(),
                ov.tableColumnWithIdentifier(&ns("name")),
            ) {
                col.setWidth((name.width() - 240.0).clamp(140.0, 280.0));
            }
            col.setHidden(!on);
        }
    }

    pub fn set_sort_indicator(&self, key: SortKey, ascending: bool) {
        self.ivars().tree.borrow_mut().sort = (key, ascending);
        let ov = self.outline();
        let d =
            NSSortDescriptor::sortDescriptorWithKey_ascending(Some(&ns(col_for(key))), ascending);
        self.ivars().applying_sort.set(true);
        ov.setSortDescriptors(&NSArray::from_retained_slice(&[d]));
        self.ivars().applying_sort.set(false);
    }
}

fn reusable_text_cell(
    ov: &NSOutlineView,
    reuse: &NSString,
    mtm: MainThreadMarker,
) -> Retained<NSTableCellView> {
    // SAFETY: owner nil is allowed; the result (if any) is a view we created with this identifier.
    if let Some(v) = unsafe { ov.makeViewWithIdentifier_owner(reuse, None) }
        && let Ok(c) = v.downcast::<NSTableCellView>()
    {
        return c;
    }
    let cell = NSTableCellView::new(mtm);
    cell.setIdentifier(Some(reuse));
    let tf = NSTextField::labelWithString(&ns(""), mtm);
    tf.setTextColor(Some(&objc2_app_kit::NSColor::secondaryLabelColor()));
    tf.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    tf.setTranslatesAutoresizingMaskIntoConstraints(false);
    cell.addSubview(&tf);
    // SAFETY: tf is a subview of cell.
    unsafe { cell.setTextField(Some(&tf)) };
    NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&[
        tf.leadingAnchor()
            .constraintEqualToAnchor_constant(&cell.leadingAnchor(), 2.0),
        tf.trailingAnchor()
            .constraintEqualToAnchor_constant(&cell.trailingAnchor(), -2.0),
        tf.centerYAnchor()
            .constraintEqualToAnchor(&cell.centerYAnchor()),
    ]));
    cell
}

fn reusable_name_cell(ov: &NSOutlineView, mtm: MainThreadMarker) -> Retained<NSTableCellView> {
    let reuse = ns("name");
    // SAFETY: as above.
    if let Some(v) = unsafe { ov.makeViewWithIdentifier_owner(&reuse, None) }
        && let Ok(c) = v.downcast::<NSTableCellView>()
    {
        return c;
    }
    let cell = NSTableCellView::new(mtm);
    cell.setIdentifier(Some(&reuse));
    let iv = NSImageView::new(mtm);
    let tf = NSTextField::labelWithString(&ns(""), mtm);
    tf.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
    let tags = NSTextField::labelWithString(&ns(""), mtm);
    tags.setIdentifier(Some(&ns("tags")));
    let cloud = NSImageView::new(mtm);
    cloud.setIdentifier(Some(&ns("cloud")));
    if let Some(img) = cloud_badge() {
        cloud.setImage(Some(&img));
    }
    cloud.setContentTintColor(Some(&objc2_app_kit::NSColor::secondaryLabelColor()));
    cloud.setHidden(true);
    let views: [&NSView; 4] = [
        iv.as_super().as_super(),
        tf.as_super().as_super(),
        tags.as_super().as_super(),
        cloud.as_super().as_super(),
    ];
    for v in views {
        v.setTranslatesAutoresizingMaskIntoConstraints(false);
        cell.addSubview(v);
    }
    // SAFETY: both are subviews of cell.
    unsafe {
        cell.setTextField(Some(&tf));
        cell.setImageView(Some(&iv));
    }
    // Let the name shrink before the badges do.
    tf.setContentCompressionResistancePriority_forOrientation(
        250.0,
        objc2_app_kit::NSLayoutConstraintOrientation::Horizontal,
    );
    NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&[
        iv.leadingAnchor()
            .constraintEqualToAnchor_constant(&cell.leadingAnchor(), 2.0),
        iv.centerYAnchor()
            .constraintEqualToAnchor(&cell.centerYAnchor()),
        iv.widthAnchor().constraintEqualToConstant(16.0),
        iv.heightAnchor().constraintEqualToConstant(16.0),
        tf.leadingAnchor()
            .constraintEqualToAnchor_constant(&iv.trailingAnchor(), 6.0),
        tf.centerYAnchor()
            .constraintEqualToAnchor(&cell.centerYAnchor()),
        tags.leadingAnchor()
            .constraintEqualToAnchor_constant(&tf.trailingAnchor(), 4.0),
        tags.centerYAnchor()
            .constraintEqualToAnchor(&cell.centerYAnchor()),
        cloud
            .leadingAnchor()
            .constraintEqualToAnchor_constant(&tags.trailingAnchor(), 4.0),
        cloud
            .centerYAnchor()
            .constraintEqualToAnchor(&cell.centerYAnchor()),
        cloud.widthAnchor().constraintEqualToConstant(14.0),
        cloud
            .trailingAnchor()
            .constraintLessThanOrEqualToAnchor_constant(&cell.trailingAnchor(), -4.0),
    ]));
    cell
}

impl ContentView for ListController {
    fn view(&self) -> Retained<NSView> {
        self.ivars()
            .scroll
            .borrow()
            .clone()
            .expect("built")
            .into_super()
    }

    fn show(&self, entries: Arc<Vec<Entry>>, show_hidden: bool) {
        if self.ivars().renaming.borrow().is_some() {
            return; // don't tear down the inline editor; the rename reloads when it finishes
        }
        let keep = self.selected_paths();
        {
            let mut tree = self.ivars().tree.borrow_mut();
            let sort = tree.sort;
            // Ids are stable per path (NSOutlineView remembers expanded items by identity), so
            // folders stay expanded across reloads and different paths never share an id.
            let ids = std::mem::take(&mut tree.ids);
            *tree = Tree {
                show_hidden,
                sort,
                ids,
                ..Default::default()
            };
            let mut v = (*entries).clone();
            sort_entries(&mut v, sort.0, sort.1);
            tree.roots = tree.add(v);
        }
        self.outline().reloadData();
        self.select_rows(&keep, false); // a refresh must not scroll the view
    }

    fn selection(&self) -> Vec<PathBuf> {
        self.selected_paths()
    }

    fn select(&self, paths: &[PathBuf]) {
        self.select_rows(paths, true);
    }

    fn focus(&self) {
        let ov = self.outline();
        if let Some(w) = ov.window() {
            w.makeFirstResponder(Some(&ov));
        }
    }

    fn context_click(&self) -> bool {
        let ov = self.outline();
        let row = ov.clickedRow();
        if row < 0 {
            return false;
        }
        if !ov.isRowSelected(row) {
            ov.selectRowIndexes_byExtendingSelection(
                &objc2_foundation::NSIndexSet::indexSetWithIndex(row as usize),
                false,
            );
        }
        true
    }

    fn set_menu(&self, menu: &objc2_app_kit::NSMenu) {
        // SAFETY: standard context menu.
        unsafe { self.outline().setMenu(Some(menu)) };
    }

    /// Finder-style inline rename: edit the name in place, stem selected.
    fn begin_rename(&self, path: &std::path::Path) -> bool {
        let ov = self.outline();
        let id = {
            let tree = self.ivars().tree.borrow();
            tree.nodes
                .iter()
                .find(|(_, n)| n.entry.path == path)
                .map(|(id, _)| *id)
        };
        let Some(id) = id else { return false };
        // SAFETY: the item is a row object of ov.
        let row = unsafe { ov.rowForItem(Some(&item_obj(id))) };
        if row < 0 {
            return false;
        }
        ov.scrollRowToVisible(row);
        let Some(cell) = ov.viewAtColumn_row_makeIfNecessary(0, row, true) else {
            return false;
        };
        let Ok(cell) = cell.downcast::<NSTableCellView>() else {
            return false;
        };
        // SAFETY: reading the cell's own outlet.
        let Some(tf) = (unsafe { cell.textField() }) else {
            return false;
        };
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        tf.setStringValue(&ns(&name)); // edit the real name, not the display name
        tf.setEditable(true);
        // SAFETY: self outlives the text field (both owned by the window).
        unsafe { tf.setDelegate(Some(ProtocolObject::from_ref(self))) };
        *self.ivars().renaming.borrow_mut() = Some(path.to_path_buf());
        if let Some(w) = ov.window() {
            w.makeFirstResponder(Some(&tf));
            // Select the name without its extension, like Finder.
            if let Some(editor) = tf.currentEditor() {
                let stem = name.rfind('.').filter(|&i| i > 0).unwrap_or(name.len());
                let utf16 = name[..stem].encode_utf16().count();
                editor.setSelectedRange(objc2_foundation::NSRange::new(0, utf16));
            }
        }
        true
    }
}
