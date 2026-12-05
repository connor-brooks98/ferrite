//! Icon view: an NSCollectionView grid with Quick Look thumbnails and an icon-size slider.

use super::cell_render::icon_for;
use super::content::{ContentCallbacks, ContentView};
use super::util::{display_name, file_url, ns};
use crate::model::{ICON_SIZE_MAX, ICON_SIZE_MIN};
use fs_core::{Entry, Kind};
use objc2::rc::{Retained, Weak};
use objc2::runtime::{NSObject, ProtocolObject};
use objc2::{ClassType, DefinedClass, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::NSDraggingInfo;
use objc2_app_kit::{
    NSBox, NSBoxType, NSCollectionView, NSCollectionViewDataSource, NSCollectionViewDelegate,
    NSCollectionViewFlowLayout, NSCollectionViewItem, NSColor, NSDragOperation, NSEvent,
    NSImageScaling, NSImageView, NSIndexPathNSCollectionViewAdditions, NSLayoutConstraint,
    NSLineBreakMode, NSPasteboardWriting, NSResponder, NSScrollView, NSSlider, NSTextAlignment,
    NSTextField, NSView, NSViewController,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSIndexPath, NSInteger, NSObjectProtocol, NSSet, NSSize,
};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::Arc;

const ITEM_ID: &str = "FerriteIconItem";

// ---------- the grid view (adds double-click) ----------

#[derive(Default)]
pub struct GridIvars {
    on_double: RefCell<Option<Box<dyn Fn()>>>,
}

define_class!(
    // SAFETY: NSCollectionView may be subclassed; we only extend mouseDown:.
    #[unsafe(super(NSCollectionView, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FerriteIconGrid"]
    #[ivars = GridIvars]
    pub struct IconGrid;

    impl IconGrid {
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            // SAFETY: calling the superclass implementation with the same event.
            let _: () = unsafe { msg_send![super(self), mouseDown: event] };
            if event.clickCount() == 2
                && let Some(f) = self.ivars().on_double.borrow().as_ref() {
                    f();
                }
        }
    }
);

// ---------- one item: icon above a centered, two-line name ----------

#[derive(Default)]
pub struct ItemIvars {
    path: RefCell<PathBuf>,
    /// Rounded highlight behind the icon when selected.
    highlight: RefCell<Option<Retained<NSBox>>>,
}

define_class!(
    // SAFETY: NSCollectionViewItem is designed to be subclassed; we override loadView/setSelected:.
    #[unsafe(super(NSCollectionViewItem, NSViewController, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FerriteIconItem"]
    #[ivars = ItemIvars]
    pub struct IconItem;

    impl IconItem {
        #[unsafe(method(loadView))]
        fn load_view(&self) {
            self.build_view();
        }

        #[unsafe(method(setSelected:))]
        fn set_selected(&self, selected: bool) {
            // SAFETY: superclass implementation with the same argument.
            let _: () = unsafe { msg_send![super(self), setSelected: selected] };
            self.paint_selection(selected);
        }
    }
);

impl IconItem {
    fn build_view(&self) {
        let mtm = self.mtm();
        let root = NSView::new(mtm);
        let highlight = NSBox::new(mtm);
        highlight.setBoxType(NSBoxType::Custom);
        highlight.setBorderWidth(0.0);
        highlight.setCornerRadius(6.0);
        highlight.setFillColor(&NSColor::quaternaryLabelColor());
        highlight.setTitlePosition(objc2_app_kit::NSTitlePosition::NoTitle);
        highlight.setHidden(true);
        let iv = NSImageView::new(mtm);
        iv.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        let tf = NSTextField::wrappingLabelWithString(&ns(""), mtm);
        tf.setAlignment(NSTextAlignment::Center);
        tf.setMaximumNumberOfLines(2);
        tf.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
        tf.setFont(Some(&objc2_app_kit::NSFont::systemFontOfSize(12.0)));
        tf.setDrawsBackground(false);
        for v in [
            highlight.as_super(),
            iv.as_super(),
            tf.as_super().as_super(),
        ] {
            v.setTranslatesAutoresizingMaskIntoConstraints(false);
            root.addSubview(v);
        }
        NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&[
            iv.topAnchor()
                .constraintEqualToAnchor_constant(&root.topAnchor(), 4.0),
            iv.centerXAnchor()
                .constraintEqualToAnchor(&root.centerXAnchor()),
            iv.widthAnchor()
                .constraintEqualToAnchor_multiplier_constant(&root.widthAnchor(), 1.0, -16.0),
            iv.bottomAnchor()
                .constraintEqualToAnchor_constant(&tf.topAnchor(), -4.0),
            // The name hugs its text (so the selection pill does too), centered, up to two lines.
            tf.centerXAnchor()
                .constraintEqualToAnchor(&root.centerXAnchor()),
            tf.widthAnchor()
                .constraintLessThanOrEqualToAnchor_constant(&root.widthAnchor(), -4.0),
            tf.bottomAnchor()
                .constraintLessThanOrEqualToAnchor_constant(&root.bottomAnchor(), -2.0),
            tf.topAnchor()
                .constraintGreaterThanOrEqualToAnchor_constant(&root.bottomAnchor(), -36.0),
            highlight
                .topAnchor()
                .constraintEqualToAnchor_constant(&iv.topAnchor(), -2.0),
            highlight
                .bottomAnchor()
                .constraintEqualToAnchor_constant(&iv.bottomAnchor(), 2.0),
            highlight
                .leadingAnchor()
                .constraintEqualToAnchor_constant(&iv.leadingAnchor(), -2.0),
            highlight
                .trailingAnchor()
                .constraintEqualToAnchor_constant(&iv.trailingAnchor(), 2.0),
        ]));
        *self.ivars().highlight.borrow_mut() = Some(highlight);
        self.setView(&root);
        self.setImageView(Some(&iv));
        self.setTextField(Some(&tf));
    }

    /// Finder-style selection: a rounded gray box behind the icon, accent pill behind the name.
    fn paint_selection(&self, selected: bool) {
        if let Some(h) = self.ivars().highlight.borrow().as_ref() {
            h.setHidden(!selected);
        }
        if let Some(tf) = self.textField() {
            tf.setDrawsBackground(selected);
            if selected {
                tf.setBackgroundColor(Some(&NSColor::selectedContentBackgroundColor()));
                tf.setTextColor(Some(&NSColor::alternateSelectedControlTextColor()));
            } else {
                tf.setTextColor(Some(&NSColor::labelColor()));
            }
        }
    }
}

// ---------- the controller ----------

type IconSizeHandler = Box<dyn Fn(u16)>;

pub struct IconIvars {
    entries: RefCell<Arc<Vec<Entry>>>,
    grid: RefCell<Option<Retained<IconGrid>>>,
    container: RefCell<Option<Retained<NSView>>>,
    slider: RefCell<Option<Retained<NSSlider>>>,
    icon_size: Cell<f64>,
    callbacks: ContentCallbacks,
    on_icon_size: RefCell<Option<IconSizeHandler>>,
    /// Filmstrip mode (gallery): one horizontal row, single selection, no slider.
    strip: bool,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "FerriteIconController"]
    #[ivars = IconIvars]
    pub struct IconController;

    unsafe impl NSObjectProtocol for IconController {}

    unsafe impl NSCollectionViewDataSource for IconController {
        #[unsafe(method(collectionView:numberOfItemsInSection:))]
        fn count(&self, _cv: &NSCollectionView, _section: NSInteger) -> NSInteger {
            self.ivars().entries.borrow().len() as NSInteger
        }

        #[unsafe(method_id(collectionView:itemForRepresentedObjectAtIndexPath:))]
        fn item(&self, cv: &NSCollectionView, ip: &NSIndexPath) -> Retained<NSCollectionViewItem> {
            self.make_item(cv, ip)
        }
    }

    unsafe impl NSCollectionViewDelegate for IconController {
        #[unsafe(method(collectionView:didSelectItemsAtIndexPaths:))]
        fn did_select(&self, _cv: &NSCollectionView, _ips: &NSSet<NSIndexPath>) {
            (self.ivars().callbacks.selection_changed)();
        }

        #[unsafe(method(collectionView:didDeselectItemsAtIndexPaths:))]
        fn did_deselect(&self, _cv: &NSCollectionView, _ips: &NSSet<NSIndexPath>) {
            (self.ivars().callbacks.selection_changed)();
        }

        #[unsafe(method(collectionView:validateDrop:proposedIndexPath:dropOperation:))]
        fn validate_drop(
            &self,
            _cv: &NSCollectionView,
            info: &ProtocolObject<dyn objc2_app_kit::NSDraggingInfo>,
            ip: &mut Retained<NSIndexPath>,
            op: std::ptr::NonNull<objc2_app_kit::NSCollectionViewDropOperation>,
        ) -> NSDragOperation {
            // SAFETY: AppKit passes a valid pointer to the proposed drop operation.
            let on = unsafe { *op.as_ptr() } == objc2_app_kit::NSCollectionViewDropOperation::On;
            self.drop_at(info, Some(&**ip), on, false)
        }

        #[unsafe(method(collectionView:acceptDrop:indexPath:dropOperation:))]
        fn accept_drop(
            &self,
            _cv: &NSCollectionView,
            info: &ProtocolObject<dyn objc2_app_kit::NSDraggingInfo>,
            ip: &NSIndexPath,
            op: objc2_app_kit::NSCollectionViewDropOperation,
        ) -> bool {
            self.drop_at(info, Some(ip), op == objc2_app_kit::NSCollectionViewDropOperation::On, true) != NSDragOperation::None
        }

        #[unsafe(method_id(collectionView:pasteboardWriterForItemAtIndexPath:))]
        fn writer(&self, _cv: &NSCollectionView, ip: &NSIndexPath) -> Option<Retained<ProtocolObject<dyn NSPasteboardWriting>>> {
            self.writer_at(ip)
        }
    }

    impl IconController {
        #[unsafe(method(iconSizeChanged:))]
        fn icon_size_changed(&self, sender: &NSSlider) {
            self.set_icon_size(sender.doubleValue());
        }
    }
);

impl IconController {
    pub fn new(
        mtm: MainThreadMarker,
        callbacks: ContentCallbacks,
        icon_size: u16,
    ) -> Retained<Self> {
        Self::with_mode(mtm, callbacks, icon_size, false)
    }

    /// The gallery's filmstrip: a single horizontal row of small thumbnails.
    pub fn new_strip(mtm: MainThreadMarker, callbacks: ContentCallbacks) -> Retained<Self> {
        Self::with_mode(mtm, callbacks, 56, true)
    }

    fn with_mode(
        mtm: MainThreadMarker,
        callbacks: ContentCallbacks,
        icon_size: u16,
        strip: bool,
    ) -> Retained<Self> {
        let ivars = IconIvars {
            entries: RefCell::new(Arc::new(Vec::new())),
            grid: RefCell::new(None),
            container: RefCell::new(None),
            slider: RefCell::new(None),
            icon_size: Cell::new(icon_size as f64),
            callbacks,
            on_icon_size: RefCell::new(None),
            strip,
        };
        let this = Self::alloc(mtm).set_ivars(ivars);
        // SAFETY: NSObject's init has this signature.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.build();
        this
    }

    /// Called when the slider moves (the window stores it in its prefs).
    pub fn on_icon_size(&self, f: Box<dyn Fn(u16)>) {
        *self.ivars().on_icon_size.borrow_mut() = Some(f);
    }

    fn build(&self) {
        let mtm = self.mtm();
        let grid: Retained<IconGrid> = {
            let g = IconGrid::alloc(mtm).set_ivars(GridIvars::default());
            // SAFETY: NSCollectionView's init has this signature.
            unsafe { msg_send![super(g), init] }
        };
        let layout = NSCollectionViewFlowLayout::new(mtm);
        layout.setMinimumInteritemSpacing(8.0);
        layout.setMinimumLineSpacing(8.0);
        layout.setSectionInset(objc2_foundation::NSEdgeInsets {
            top: 12.0,
            left: 12.0,
            bottom: 12.0,
            right: 12.0,
        });
        grid.setCollectionViewLayout(Some(&layout));
        grid.setSelectable(true);
        grid.setAllowsMultipleSelection(!self.ivars().strip);
        if self.ivars().strip {
            layout.setScrollDirection(objc2_app_kit::NSCollectionViewScrollDirection::Horizontal);
        }
        grid.setBackgroundColors(Some(&NSArray::from_retained_slice(&[
            NSColor::controlBackgroundColor(),
        ])));
        // SAFETY: registering our item class for reuse.
        unsafe { grid.registerClass_forItemWithIdentifier(Some(IconItem::class()), &ns(ITEM_ID)) };
        // self outlives the grid (both owned by the window controller).
        grid.setDataSource(Some(ProtocolObject::from_ref(self)));
        grid.setDelegate(Some(ProtocolObject::from_ref(self)));
        grid.setDraggingSourceOperationMask_forLocal(NSDragOperation::Every, true);
        grid.setDraggingSourceOperationMask_forLocal(NSDragOperation::Every, false);
        // SAFETY: NSPasteboardTypeFileURL is a valid constant.
        grid.registerForDraggedTypes(&NSArray::from_slice(&[unsafe {
            objc2_app_kit::NSPasteboardTypeFileURL
        }]));
        let weak = Weak::from_retained(&self.retain());
        *grid.ivars().on_double.borrow_mut() = Some(Box::new(move || {
            if let Some(me) = weak.load() {
                let sel = me.selection();
                if !sel.is_empty() {
                    (me.ivars().callbacks.open)(sel);
                }
            }
        }));

        let scroll = NSScrollView::new(mtm);
        scroll.setDocumentView(Some(&grid));
        scroll.setHasVerticalScroller(!self.ivars().strip);
        scroll.setHasHorizontalScroller(self.ivars().strip);
        scroll.setAutohidesScrollers(true);

        // SAFETY: self implements iconSizeChanged: and outlives the slider.
        let slider = unsafe {
            NSSlider::sliderWithValue_minValue_maxValue_target_action(
                self.ivars().icon_size.get(),
                ICON_SIZE_MIN as f64,
                ICON_SIZE_MAX as f64,
                Some(self),
                Some(sel!(iconSizeChanged:)),
                mtm,
            )
        };
        slider.setControlSize(objc2_app_kit::NSControlSize::Small);
        slider.setContinuous(true);
        slider.setHidden(self.ivars().strip);
        let bottom_gap = if self.ivars().strip { 0.0 } else { -28.0 };

        let container = NSView::new(mtm);
        for v in [scroll.as_super(), slider.as_super().as_super()] {
            v.setTranslatesAutoresizingMaskIntoConstraints(false);
            container.addSubview(v);
        }
        NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&[
            scroll
                .topAnchor()
                .constraintEqualToAnchor(&container.topAnchor()),
            scroll
                .leadingAnchor()
                .constraintEqualToAnchor(&container.leadingAnchor()),
            scroll
                .trailingAnchor()
                .constraintEqualToAnchor(&container.trailingAnchor()),
            scroll
                .bottomAnchor()
                .constraintEqualToAnchor_constant(&container.bottomAnchor(), bottom_gap),
            slider
                .trailingAnchor()
                .constraintEqualToAnchor_constant(&container.trailingAnchor(), -12.0),
            slider
                .bottomAnchor()
                .constraintEqualToAnchor_constant(&container.bottomAnchor(), -5.0),
            slider.widthAnchor().constraintEqualToConstant(120.0),
        ]));
        self.apply_item_size(&layout);
        *self.ivars().grid.borrow_mut() = Some(grid);
        *self.ivars().container.borrow_mut() = Some(container);
        *self.ivars().slider.borrow_mut() = Some(slider);
    }

    fn grid(&self) -> Retained<IconGrid> {
        self.ivars().grid.borrow().clone().expect("built")
    }

    fn apply_item_size(&self, layout: &NSCollectionViewFlowLayout) {
        let s = self.ivars().icon_size.get();
        if self.ivars().strip {
            layout.setItemSize(NSSize::new(s + 16.0, s + 16.0)); // no names in the filmstrip
            layout.setSectionInset(objc2_foundation::NSEdgeInsets {
                top: 6.0,
                left: 8.0,
                bottom: 6.0,
                right: 8.0,
            });
        } else {
            layout.setItemSize(NSSize::new((s + 24.0).max(88.0), s + 44.0));
        }
    }

    pub fn set_icon_size(&self, s: f64) {
        let s = s.clamp(ICON_SIZE_MIN as f64, ICON_SIZE_MAX as f64).round();
        self.ivars().icon_size.set(s);
        if let Some(slider) = self.ivars().slider.borrow().as_ref() {
            slider.setDoubleValue(s);
        }
        let grid = self.grid();
        if let Some(layout) = grid
            .collectionViewLayout()
            .and_then(|l| l.downcast::<NSCollectionViewFlowLayout>().ok())
        {
            self.apply_item_size(&layout);
        }
        let keep = self.selection();
        grid.reloadData();
        self.select(&keep);
        if let Some(f) = self.ivars().on_icon_size.borrow().as_ref() {
            f(s as u16);
        }
    }

    fn make_item(&self, cv: &NSCollectionView, ip: &NSIndexPath) -> Retained<NSCollectionViewItem> {
        let item = cv.makeItemWithIdentifier_forIndexPath(&ns(ITEM_ID), ip);
        let entries = self.ivars().entries.borrow();
        let Some(e) = entries.get(ip.item() as usize) else {
            return item;
        };
        let size = self.ivars().icon_size.get();
        if let Some(tf) = item.textField() {
            tf.setHidden(self.ivars().strip);
            tf.setStringValue(&ns(&display_name(&e.path)));
            // Wrap at the item width so long names take two lines instead of widening the pill.
            tf.setPreferredMaxLayoutWidth((size + 24.0).max(88.0) - 6.0);
        }
        if let Some(iv) = item.imageView() {
            let cached = super::thumbnails::cached(&e.path, e.modified, size);
            iv.setImage(Some(&cached.unwrap_or_else(|| icon_for(e, size))));
        }
        if let Ok(icon_item) = item.clone().downcast::<IconItem>() {
            *icon_item.ivars().path.borrow_mut() = e.path.clone();
            if wants_thumbnail(e) {
                let weak = Weak::from_retained(&icon_item);
                let path = e.path.clone();
                super::thumbnails::request(
                    &e.path,
                    e.modified,
                    size,
                    e.flags.is_dataless(),
                    move |img| {
                        // The item may have been reused for another file by now.
                        if let Some(it) = weak.load()
                            && *it.ivars().path.borrow() == path
                            && let Some(iv) = it.imageView()
                        {
                            iv.setImage(Some(&img));
                        }
                    },
                );
            }
        }
        item
    }

    /// Dropped onto a folder's icon → into it; anywhere else → into the shown folder.
    fn drop_at(
        &self,
        info: &ProtocolObject<dyn objc2_app_kit::NSDraggingInfo>,
        ip: Option<&NSIndexPath>,
        on_item: bool,
        perform: bool,
    ) -> NSDragOperation {
        let folder = if on_item {
            let entries = self.ivars().entries.borrow();
            ip.and_then(|ip| entries.get(ip.item() as usize))
                .filter(|e| e.flags.is_dir() && !e.flags.is_package())
                .map(|e| e.path.clone())
        } else {
            None
        };
        let paths = super::dragdrop::dragged_paths(info);
        (self.ivars().callbacks.drop)(paths, folder, info.draggingSourceOperationMask(), perform)
    }

    fn writer_at(
        &self,
        ip: &NSIndexPath,
    ) -> Option<Retained<ProtocolObject<dyn NSPasteboardWriting>>> {
        let entries = self.ivars().entries.borrow();
        let e = entries.get(ip.item() as usize)?;
        Some(ProtocolObject::from_retained(file_url(&e.path)))
    }
}

/// Only kinds with a meaningful preview get a Quick Look thumbnail; others keep their icon.
fn wants_thumbnail(e: &Entry) -> bool {
    !e.flags.is_dir()
        && matches!(
            e.kind,
            Kind::Image | Kind::Video | Kind::Pdf | Kind::Document | Kind::Text | Kind::Code
        )
}

impl ContentView for IconController {
    fn view(&self) -> Retained<NSView> {
        self.ivars().container.borrow().clone().expect("built")
    }

    fn show(&self, entries: Arc<Vec<Entry>>, _show_hidden: bool) {
        let keep = self.selection();
        *self.ivars().entries.borrow_mut() = entries;
        let grid = self.grid();
        grid.reloadData();
        // reloadData finishes on the next layout pass and would drop a selection made before it.
        grid.layoutSubtreeIfNeeded();
        self.select(&keep);
    }

    fn selection(&self) -> Vec<PathBuf> {
        let grid = self.grid();
        let entries = self.ivars().entries.borrow();
        let mut idx: Vec<usize> = grid
            .selectionIndexPaths()
            .iter()
            .map(|ip| ip.item() as usize)
            .collect();
        idx.sort_unstable();
        idx.into_iter()
            .filter_map(|i| entries.get(i).map(|e| e.path.clone()))
            .collect()
    }

    fn select(&self, paths: &[PathBuf]) {
        let grid = self.grid();
        let entries = self.ivars().entries.borrow();
        let wanted: std::collections::HashSet<&std::path::Path> =
            paths.iter().map(|p| p.as_path()).collect();
        let ips: Vec<Retained<NSIndexPath>> = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| wanted.contains(e.path.as_path()))
            .map(|(i, _)| NSIndexPath::indexPathForItem_inSection(i as NSInteger, 0))
            .collect();
        let set = NSSet::from_retained_slice(&ips);
        grid.setSelectionIndexPaths(&set);
        if !ips.is_empty() {
            grid.scrollToItemsAtIndexPaths_scrollPosition(
                &set,
                objc2_app_kit::NSCollectionViewScrollPosition::NearestHorizontalEdge,
            );
        }
    }

    fn focus(&self) {
        let grid = self.grid();
        if let Some(w) = grid.window() {
            w.makeFirstResponder(Some(&grid));
        }
    }

    fn context_click(&self) -> bool {
        let grid = self.grid();
        let mtm = self.mtm();
        let Some(ev) = objc2_app_kit::NSApplication::sharedApplication(mtm).currentEvent() else {
            return false;
        };
        let pt = grid.convertPoint_fromView(ev.locationInWindow(), None);
        let Some(ip) = grid.indexPathForItemAtPoint(pt) else {
            return false;
        };
        let Some(path) = self
            .ivars()
            .entries
            .borrow()
            .get(ip.item() as usize)
            .map(|e| e.path.clone())
        else {
            return false;
        };
        if !self.selection().contains(&path) {
            self.select(&[path]);
        }
        true
    }

    fn set_menu(&self, menu: &objc2_app_kit::NSMenu) {
        // SAFETY: standard context menu.
        unsafe { self.grid().setMenu(Some(menu)) };
    }

    fn begin_rename(&self, _path: &std::path::Path) -> bool {
        false
    }
}
