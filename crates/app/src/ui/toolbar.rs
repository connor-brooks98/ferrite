//! Toolbar items. The window controller is the NSToolbarDelegate and target of every item.
//! Left to right: back/forward · (title) · flexible space · view switcher · sort · hidden files ·
//! action menu · search.

use super::util::ns;
use crate::model::ViewMode;
use fs_core::SortKey;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{MainThreadOnly, sel};
use objc2_app_kit::{
    NSImage, NSMenu, NSMenuItem, NSMenuToolbarItem, NSSearchToolbarItem, NSSegmentSwitchTracking,
    NSSegmentedControl, NSToolbar, NSToolbarFlexibleSpaceItemIdentifier, NSToolbarItem,
};
use objc2_foundation::{MainThreadMarker, NSArray, NSCopying, NSString};

pub const NAV_ID: &str = "ferrite.nav";
pub const VIEW_ID: &str = "ferrite.view";
pub const SORT_ID: &str = "ferrite.sort";
pub const HIDDEN_ID: &str = "ferrite.hidden";
pub const ACTION_ID: &str = "ferrite.action";
pub const SEARCH_ID: &str = "ferrite.search";

pub const SORT_CHOICES: &[(&str, SortKey)] = &[
    ("Name", SortKey::Name),
    ("Kind", SortKey::Kind),
    ("Date Modified", SortKey::Modified),
    ("Date Created", SortKey::Created),
    ("Date Added", SortKey::Added),
    ("Size", SortKey::Size),
];

pub fn make_toolbar(mtm: MainThreadMarker) -> Retained<NSToolbar> {
    let tb = NSToolbar::initWithIdentifier(NSToolbar::alloc(mtm), &ns("FerriteBrowserToolbar"));
    tb.setDisplayMode(objc2_app_kit::NSToolbarDisplayMode::IconOnly);
    tb.setAllowsUserCustomization(false);
    tb
}

/// Item identifiers, left to right.
pub fn default_items() -> Retained<NSArray<NSString>> {
    // SAFETY: NSToolbarFlexibleSpaceItemIdentifier is a valid constant.
    let flex = unsafe { NSToolbarFlexibleSpaceItemIdentifier };
    NSArray::from_retained_slice(&[
        ns(NAV_ID),
        flex.copy(),
        ns(VIEW_ID),
        ns(SORT_ID),
        ns(HIDDEN_ID),
        ns(ACTION_ID),
        ns(SEARCH_ID),
    ])
}

fn symbol(name: &str, label: &str) -> Retained<NSImage> {
    NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns(name), Some(&ns(label)))
        .unwrap_or_else(|| {
            NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns("questionmark"), None)
                .unwrap()
        })
}

fn menu_item(
    mtm: MainThreadMarker,
    title: &str,
    action: Sel,
    tag: isize,
    target: Option<&AnyObject>,
) -> Retained<NSMenuItem> {
    // SAFETY: plain menu item construction.
    let it = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &ns(title),
            Some(action),
            &ns(""),
        )
    };
    it.setTag(tag);
    // SAFETY: the target (the window controller) outlives the toolbar; nil = first responder.
    unsafe { it.setTarget(target) };
    it
}

fn segmented(
    mtm: MainThreadMarker,
    images: &[(&str, &str)],
    tracking: NSSegmentSwitchTracking,
    action: Sel,
    target: &AnyObject,
) -> Retained<NSSegmentedControl> {
    let imgs: Vec<Retained<NSImage>> = images.iter().map(|(n, l)| symbol(n, l)).collect();
    let arr = NSArray::from_retained_slice(&imgs);
    // SAFETY: target implements `action` and outlives the control.
    let c = unsafe {
        NSSegmentedControl::segmentedControlWithImages_trackingMode_target_action(
            &arr,
            tracking,
            Some(target),
            Some(action),
            mtm,
        )
    };
    for (i, (_, l)) in images.iter().enumerate() {
        c.setToolTip_forSegment(Some(&ns(l)), i as isize);
    }
    c
}

pub fn make_item(
    mtm: MainThreadMarker,
    id: &NSString,
    target: &AnyObject,
) -> Option<Retained<NSToolbarItem>> {
    let ident = id.to_string();
    let item: Retained<NSToolbarItem> = match ident.as_str() {
        NAV_ID => {
            let it = NSToolbarItem::initWithItemIdentifier(NSToolbarItem::alloc(mtm), id);
            let c = segmented(
                mtm,
                &[("chevron.left", "Back"), ("chevron.right", "Forward")],
                NSSegmentSwitchTracking::Momentary,
                sel!(navSegment:),
                target,
            );
            c.setSegmentStyle(objc2_app_kit::NSSegmentStyle::Separated);
            it.setView(Some(&c));
            it.setLabel(&ns("Back/Forward"));
            it.setNavigational(true);
            it
        }
        VIEW_ID => {
            let it = NSToolbarItem::initWithItemIdentifier(NSToolbarItem::alloc(mtm), id);
            let c = segmented(
                mtm,
                &[
                    ("square.grid.2x2", "Icons"),
                    ("list.bullet", "List"),
                    ("rectangle.split.3x1", "Gallery"),
                ],
                NSSegmentSwitchTracking::SelectOne,
                sel!(viewSegment:),
                target,
            );
            it.setView(Some(&c));
            it.setLabel(&ns("View"));
            it
        }
        SORT_ID => {
            let it = NSMenuToolbarItem::initWithItemIdentifier(NSMenuToolbarItem::alloc(mtm), id);
            let menu = NSMenu::new(mtm);
            for (i, (title, _)) in SORT_CHOICES.iter().enumerate() {
                menu.addItem(&menu_item(
                    mtm,
                    title,
                    sel!(sortByTag:),
                    i as isize,
                    Some(target),
                ));
            }
            it.setMenu(&menu);
            it.setImage(Some(&symbol("arrow.up.arrow.down", "Sort By")));
            it.setShowsIndicator(true);
            it.setLabel(&ns("Sort By"));
            it.into_super()
        }
        HIDDEN_ID => {
            let it = NSToolbarItem::initWithItemIdentifier(NSToolbarItem::alloc(mtm), id);
            it.setImage(Some(&symbol("eye.slash", "Show Hidden Files")));
            it.setLabel(&ns("Hidden Files"));
            it.setToolTip(Some(&ns("Show Hidden Files (⇧⌘.)")));
            // SAFETY: target implements toggleHiddenFiles:.
            unsafe {
                it.setTarget(Some(target));
                it.setAction(Some(sel!(toggleHiddenFiles:)));
            }
            it.setBordered(true);
            it
        }
        ACTION_ID => {
            let it = NSMenuToolbarItem::initWithItemIdentifier(NSMenuToolbarItem::alloc(mtm), id);
            let menu = NSMenu::new(mtm);
            // nil target: these go through the responder chain like the menu bar.
            for (title, action) in [
                ("New Folder", sel!(newFolder:)),
                ("Get Info", sel!(getInfo:)),
                ("Copy Path", sel!(copyPath:)),
                ("Show Hidden Files", sel!(toggleHiddenFiles:)),
            ] {
                menu.addItem(&menu_item(mtm, title, action, 0, None));
            }
            it.setMenu(&menu);
            it.setImage(Some(&symbol("ellipsis.circle", "Action")));
            it.setShowsIndicator(true);
            it.setLabel(&ns("Action"));
            it.into_super()
        }
        SEARCH_ID => {
            let it =
                NSSearchToolbarItem::initWithItemIdentifier(NSSearchToolbarItem::alloc(mtm), id);
            let field = it.searchField();
            field.setPlaceholderString(Some(&ns("Search")));
            field.setSendsSearchStringImmediately(true);
            field.setSendsWholeSearchString(false);
            // SAFETY: target implements searchChanged: and outlives the toolbar.
            unsafe {
                field.setTarget(Some(target));
                field.setAction(Some(sel!(searchChanged:)));
            }
            it.setLabel(&ns("Search"));
            it.into_super()
        }
        _ => return None,
    };
    Some(item)
}

/// Bring the toolbar in line with the window's state.
pub fn sync(
    toolbar: &NSToolbar,
    can_back: bool,
    can_forward: bool,
    view: ViewMode,
    show_hidden: bool,
) {
    for it in toolbar.items().iter() {
        let id = it.itemIdentifier().to_string();
        let seg = it
            .view()
            .and_then(|v| v.downcast::<NSSegmentedControl>().ok());
        match (id.as_str(), seg) {
            (NAV_ID, Some(c)) => {
                c.setEnabled_forSegment(can_back, 0);
                c.setEnabled_forSegment(can_forward, 1);
            }
            (VIEW_ID, Some(c)) => {
                let i = match view {
                    ViewMode::Icon => 0,
                    ViewMode::List => 1,
                    ViewMode::Gallery => 2,
                };
                c.setSelectedSegment(i);
            }
            (HIDDEN_ID, _) => {
                let (name, tip) = if show_hidden {
                    ("eye", "Hide Hidden Files (⇧⌘.)")
                } else {
                    ("eye.slash", "Show Hidden Files (⇧⌘.)")
                };
                it.setImage(Some(&symbol(name, tip)));
                it.setToolTip(Some(&ns(tip)));
            }
            _ => {}
        }
    }
}
