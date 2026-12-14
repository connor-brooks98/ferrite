//! Right-click menus, rebuilt each time they open (window controller is the NSMenuDelegate).
//! Most items use a nil target, so they travel the responder chain like the menu bar.

use super::cell_render::tag_color;
use super::util::{display_name, file_url, ns, url_path};
use fs_core::Tag;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{MainThreadOnly, sel};
use objc2_app_kit::{NSImage, NSMenu, NSMenuItem, NSWorkspace};
use objc2_foundation::{MainThreadMarker, NSCopying, NSSize, NSString};
use std::path::{Path, PathBuf};

fn item(mtm: MainThreadMarker, title: &str, action: Option<Sel>) -> Retained<NSMenuItem> {
    // SAFETY: plain menu item construction.
    unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &ns(title),
            action,
            &ns(""),
        )
    }
}

fn sep(mtm: MainThreadMarker) -> Retained<NSMenuItem> {
    NSMenuItem::separatorItem(mtm)
}

/// Fill `menu` for a right-click on the selected items.
pub fn fill_item_menu(
    mtm: MainThreadMarker,
    menu: &NSMenu,
    selection: &[PathBuf],
    target: &AnyObject,
    in_trash: bool,
    favorite: Option<bool>,
) {
    let n = selection.len();
    let one = selection.first().filter(|_| n == 1);
    if in_trash {
        menu.addItem(&item(mtm, "Put Back", Some(sel!(putBack:))));
        menu.addItem(&item(mtm, "Move To…", Some(sel!(moveToFolder:))));
        menu.addItem(&sep(mtm));
    }
    menu.addItem(&item(mtm, "Open", Some(sel!(openSelection:))));
    if one.is_some_and(|p| !in_trash && super::window::can_view(p)) {
        menu.addItem(&item(mtm, "Open in Ferrite Viewer", Some(sel!(openInViewer:))));
    }
    if let Some(p) = one {
        let ow = item(mtm, "Open With", None);
        ow.setSubmenu(Some(&open_with_menu(mtm, p, target)));
        menu.addItem(&ow);
    }
    menu.addItem(&sep(mtm));
    if in_trash {
        menu.addItem(&item(mtm, "Empty Trash…", Some(sel!(emptyTrash:))));
    } else {
        menu.addItem(&item(mtm, "Move to Trash", Some(sel!(moveToTrash:))));
    }
    // A single folder: Some(false) = can be added to the sidebar, Some(true) = already there.
    match favorite {
        Some(false) => menu.addItem(&item(mtm, "Add to Favorites", Some(sel!(addToFavorites:)))),
        Some(true) => menu.addItem(&item(
            mtm,
            "Remove from Favorites",
            Some(sel!(removeFromFavorites:)),
        )),
        None => {}
    }
    menu.addItem(&sep(mtm));
    menu.addItem(&item(mtm, "Get Info", Some(sel!(getInfo:))));
    if one.is_some() {
        menu.addItem(&item(mtm, "Rename", Some(sel!(renameSelection:))));
    }
    let compress_title = match one {
        Some(p) => format!("Compress “{}”", display_name(p)),
        None => format!("Compress {n} Items"),
    };
    menu.addItem(&item(mtm, &compress_title, Some(sel!(compressSelection:))));
    menu.addItem(&item(mtm, "Duplicate", Some(sel!(duplicateSelection:))));
    menu.addItem(&item(mtm, "Make Alias", Some(sel!(makeAlias:))));
    let ql_title = match one {
        Some(p) => format!("Quick Look “{}”", display_name(p)),
        None => format!("Quick Look {n} Items"),
    };
    menu.addItem(&item(mtm, &ql_title, Some(sel!(quickLook:))));
    menu.addItem(&sep(mtm));
    let copy_title = match one {
        Some(p) => format!("Copy “{}”", display_name(p)),
        None => format!("Copy {n} Items"),
    };
    menu.addItem(&item(mtm, &copy_title, Some(sel!(copy:))));
    menu.addItem(&item(mtm, "Copy Path", Some(sel!(copyPath:))));
    menu.addItem(&item(mtm, "Share…", Some(sel!(shareSelection:))));
    menu.addItem(&sep(mtm));
    add_tag_items(mtm, menu, selection);
    menu.addItem(&sep(mtm));
    // System services (e.g. "New Terminal at Folder") for the selected files.
    let services = item(mtm, "Services", None);
    let sm = NSMenu::new(mtm);
    services.setSubmenu(Some(&sm));
    menu.addItem(&services);
    objc2_app_kit::NSApplication::sharedApplication(mtm).setServicesMenu(Some(&sm));
}

/// Fill `menu` for a right-click on the path bar.
pub fn fill_path_bar_menu(mtm: MainThreadMarker, menu: &NSMenu) {
    menu.addItem(&item(mtm, "Copy Path", Some(sel!(copyLocationPath:))));
}

/// Fill `menu` for a right-click on empty space in the Trash view.
pub fn fill_trash_background_menu(mtm: MainThreadMarker, menu: &NSMenu) {
    menu.addItem(&item(mtm, "Empty Trash…", Some(sel!(emptyTrash:))));
}

/// Fill `menu` for a right-click on empty space in the folder.
pub fn fill_background_menu(
    mtm: MainThreadMarker,
    menu: &NSMenu,
    show_hidden: bool,
    can_paste: bool,
) {
    menu.addItem(&item(mtm, "New Folder", Some(sel!(newFolder:))));
    menu.addItem(&sep(mtm));
    menu.addItem(&item(mtm, "Get Info", Some(sel!(getInfo:))));
    if can_paste {
        menu.addItem(&item(mtm, "Paste", Some(sel!(paste:))));
    }
    menu.addItem(&sep(mtm));
    let view = item(mtm, "View", None);
    let vm = NSMenu::new(mtm);
    for (t, a) in [
        ("as Icons", sel!(viewAsIcons:)),
        ("as List", sel!(viewAsList:)),
        ("as Gallery", sel!(viewAsGallery:)),
    ] {
        vm.addItem(&item(mtm, t, Some(a)));
    }
    view.setSubmenu(Some(&vm));
    menu.addItem(&view);
    menu.addItem(&item(
        mtm,
        if show_hidden {
            "Hide Hidden Files"
        } else {
            "Show Hidden Files"
        },
        Some(sel!(toggleHiddenFiles:)),
    ));
}

/// Apps that can open `p` (default first), plus "Other…".
fn open_with_menu(mtm: MainThreadMarker, p: &Path, target: &AnyObject) -> Retained<NSMenu> {
    let menu = NSMenu::new(mtm);
    let ws = NSWorkspace::sharedWorkspace();
    let url = file_url(p);
    let default = ws
        .URLForApplicationToOpenURL(&url)
        .and_then(|u| url_path(&u));
    let mut apps: Vec<PathBuf> = ws
        .URLsForApplicationsToOpenURL(&url)
        .iter()
        .filter_map(|u| url_path(&u))
        .collect();
    apps.sort_by_key(|a| (Some(a) != default.as_ref(), display_name(a).to_lowercase()));
    apps.dedup();
    for (i, app) in apps.iter().enumerate() {
        let title = if Some(app) == default.as_ref() {
            format!("{} (default)", display_name(app))
        } else {
            display_name(app)
        };
        let it = item(mtm, &title, Some(sel!(openWithApp:)));
        // SAFETY: the window controller outlives the menu.
        unsafe { it.setTarget(Some(target)) };
        // SAFETY: an NSString path is a valid represented object.
        unsafe { it.setRepresentedObject(Some(&ns(&app.to_string_lossy()))) };
        let icon = ws.iconForFile(&ns(&app.to_string_lossy()));
        icon.setSize(NSSize::new(16.0, 16.0));
        it.setImage(Some(&icon));
        menu.addItem(&it);
        if i == 0 && apps.len() > 1 {
            menu.addItem(&sep(mtm));
        }
    }
    menu.addItem(&sep(mtm));
    let other = item(mtm, "Other…", Some(sel!(openWithOther:)));
    // SAFETY: as above.
    unsafe { other.setTarget(Some(target)) };
    menu.addItem(&other);
    menu
}

/// A "Tags" item whose submenu lists the seven colors, each with its color dot.
fn add_tag_items(mtm: MainThreadMarker, menu: &NSMenu, selection: &[PathBuf]) {
    let tags = item(mtm, "Tags", None);
    let sub = NSMenu::new(mtm);
    fill_tag_menu(mtm, &sub, selection);
    tags.setSubmenu(Some(&sub));
    menu.addItem(&tags);
}

/// Seven color dots; a checkmark when every selected item has that tag.
fn fill_tag_menu(mtm: MainThreadMarker, menu: &NSMenu, selection: &[PathBuf]) {
    let current: Vec<Vec<Tag>> = selection.iter().map(|p| fs_core::read_tags(p)).collect();
    for (i, t) in Tag::standard().into_iter().enumerate() {
        let it = item(mtm, &t.name, Some(sel!(toggleTag:)));
        it.setTag(i as isize);
        if let Some(img) =
            NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns("circle.fill"), None)
        {
            let tinted = tinted(&img, &tag_color(t.color));
            it.setImage(Some(&tinted));
        }
        let all = !current.is_empty()
            && current
                .iter()
                .all(|tags| tags.iter().any(|x| x.name == t.name));
        it.setState(if all { 1 } else { 0 });
        menu.addItem(&it);
    }
}

/// An SF Symbol drawn in a color. Menus draw template images in the text color, so the
/// colored copy is marked non-template or every dot would come out grey.
fn tinted(img: &NSImage, color: &objc2_app_kit::NSColor) -> Retained<NSImage> {
    let palette = objc2_foundation::NSArray::from_slice(&[color]);
    let config = objc2_app_kit::NSImageSymbolConfiguration::configurationWithPaletteColors(&palette);
    let out = img
        .imageWithSymbolConfiguration(&config)
        .unwrap_or_else(|| img.copy());
    out.setTemplate(false);
    out
}

pub fn path_string(paths: &[PathBuf]) -> Retained<NSString> {
    ns(&paths
        .iter()
        .map(|p| p.to_string_lossy())
        .collect::<Vec<_>>()
        .join("\n"))
}
