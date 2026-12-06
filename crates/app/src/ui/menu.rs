//! The main menu, with Finder's shortcuts. Every item targets the first responder (nil target),
//! so the key window's controller handles it; items nobody handles are disabled automatically.

use objc2::rc::Retained;
use objc2::runtime::Sel;
use objc2::{MainThreadOnly, sel};
use objc2_app_kit::{NSApplication, NSEventModifierFlags, NSMenu, NSMenuItem};
use objc2_foundation::{MainThreadMarker, NSString};

const CMD: NSEventModifierFlags = NSEventModifierFlags::Command;
const SHIFT: NSEventModifierFlags = NSEventModifierFlags::Shift;
const OPT: NSEventModifierFlags = NSEventModifierFlags::Option;
const CTRL: NSEventModifierFlags = NSEventModifierFlags::Control;

pub const KEY_UP: &str = "\u{F700}";
pub const KEY_BACKSPACE: &str = "\u{8}";

pub(super) fn item(
    mtm: MainThreadMarker,
    title: &str,
    action: Option<Sel>,
    key: &str,
    mods: NSEventModifierFlags,
) -> Retained<NSMenuItem> {
    // SAFETY: plain menu item construction.
    let it = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            action,
            &NSString::from_str(key),
        )
    };
    if !key.is_empty() {
        it.setKeyEquivalentModifierMask(mods);
    }
    it
}

/// A hidden item that still answers a plain key (Space → Quick Look, Return → Rename, as in
/// Finder). The window disables them while a text field is being edited.
fn hidden_key(mtm: MainThreadMarker, title: &str, action: Sel, key: &str) -> Retained<NSMenuItem> {
    let it = item(mtm, title, Some(action), key, NSEventModifierFlags::empty());
    it.setKeyEquivalentModifierMask(NSEventModifierFlags::empty());
    it.setHidden(true);
    it.setAllowsKeyEquivalentWhenHidden(true);
    it
}

pub(super) fn sep(mtm: MainThreadMarker) -> Retained<NSMenuItem> {
    NSMenuItem::separatorItem(mtm)
}

pub(super) fn submenu(
    mtm: MainThreadMarker,
    bar: &NSMenu,
    title: &str,
    items: Vec<Retained<NSMenuItem>>,
) -> Retained<NSMenu> {
    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(title));
    for i in items {
        menu.addItem(&i);
    }
    let host = item(mtm, title, None, "", NSEventModifierFlags::empty());
    host.setSubmenu(Some(&menu));
    bar.addItem(&host);
    menu
}

pub fn build_main_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let bar = NSMenu::new(mtm);
    let i = |t: &str, a: Sel, k: &str, m: NSEventModifierFlags| item(mtm, t, Some(a), k, m);
    let none = NSEventModifierFlags::empty();

    // Ferrite
    let services_host = item(mtm, "Services", None, "", none);
    let services = NSMenu::new(mtm);
    services_host.setSubmenu(Some(&services));
    submenu(
        mtm,
        &bar,
        "Ferrite",
        vec![
            i(
                "About Ferrite",
                sel!(orderFrontStandardAboutPanel:),
                "",
                none,
            ),
            sep(mtm),
            i("Check for Updates…", sel!(checkForUpdates:), "", none),
            i("Settings…", sel!(showSettings:), ",", CMD),
            sep(mtm),
            services_host,
            sep(mtm),
            i("Hide Ferrite", sel!(hide:), "h", CMD),
            i("Hide Others", sel!(hideOtherApplications:), "h", CMD | OPT),
            i("Show All", sel!(unhideAllApplications:), "", none),
            sep(mtm),
            i("Quit Ferrite", sel!(terminate:), "q", CMD),
        ],
    );

    submenu(
        mtm,
        &bar,
        "File",
        vec![
            i("New Window", sel!(newWindow:), "n", CMD),
            i("New Folder", sel!(newFolder:), "n", CMD | SHIFT),
            sep(mtm),
            i("Open", sel!(openSelection:), "o", CMD),
            i("Close Window", sel!(performClose:), "w", CMD),
            sep(mtm),
            i("Get Info", sel!(getInfo:), "i", CMD),
            i(
                "Show in Enclosing Folder",
                sel!(showInEnclosingFolder:),
                "r",
                CMD,
            ),
            i("Rename", sel!(renameSelection:), "", none),
            sep(mtm),
            i("Compress", sel!(compressSelection:), "", none),
            i("Duplicate", sel!(duplicateSelection:), "d", CMD),
            i("Make Alias", sel!(makeAlias:), "", none),
            i("Quick Look", sel!(quickLook:), "y", CMD),
            hidden_key(mtm, "Quick Look", sel!(quickLook:), " "),
            hidden_key(mtm, "Rename", sel!(renameSelection:), "\r"),
            sep(mtm),
            i("Move to Trash", sel!(moveToTrash:), KEY_BACKSPACE, CMD),
            i("Empty Trash…", sel!(emptyTrash:), KEY_BACKSPACE, CMD | SHIFT),
        ],
    );

    submenu(
        mtm,
        &bar,
        "Edit",
        vec![
            i("Undo", sel!(undo:), "z", CMD),
            sep(mtm),
            i("Cut", sel!(cut:), "x", CMD),
            i("Copy", sel!(copy:), "c", CMD),
            i("Paste", sel!(paste:), "v", CMD),
            i("Move Item Here", sel!(moveItemHere:), "v", CMD | OPT),
            i("Copy Path", sel!(copyPath:), "c", CMD | OPT),
            i("Select All", sel!(selectAll:), "a", CMD),
        ],
    );

    submenu(
        mtm,
        &bar,
        "View",
        vec![
            i("as Icons", sel!(viewAsIcons:), "1", CMD),
            i("as List", sel!(viewAsList:), "2", CMD),
            i("as Gallery", sel!(viewAsGallery:), "3", CMD),
            sep(mtm),
            i("Show Preview", sel!(togglePreviewPane:), "p", CMD | SHIFT),
            i(
                "Double-Click Opens in Ferrite Viewer",
                sel!(toggleDoubleClickViewer:),
                "",
                none,
            ),
            sep(mtm),
            i(
                "Show Hidden Files",
                sel!(toggleHiddenFiles:),
                ".",
                CMD | SHIFT,
            ),
            sep(mtm),
            i(
                "Enter Full Screen",
                sel!(toggleFullScreen:),
                "f",
                CMD | CTRL,
            ),
        ],
    );

    submenu(
        mtm,
        &bar,
        "Go",
        vec![
            i("Back", sel!(goBack:), "[", CMD),
            i("Forward", sel!(goForward:), "]", CMD),
            i("Enclosing Folder", sel!(goEnclosing:), KEY_UP, CMD),
            sep(mtm),
            i("Recents", sel!(goRecents:), "f", CMD | SHIFT),
            i("Documents", sel!(goDocuments:), "o", CMD | SHIFT),
            i("Desktop", sel!(goDesktop:), "d", CMD | SHIFT),
            i("Downloads", sel!(goDownloads:), "l", CMD | OPT),
            i("Home", sel!(goHome:), "h", CMD | SHIFT),
            i("Applications", sel!(goApplications:), "a", CMD | SHIFT),
            i("iCloud Drive", sel!(goICloud:), "i", CMD | SHIFT),
            sep(mtm),
            i("Go to Folder…", sel!(goToFolder:), "g", CMD | SHIFT),
            i("Connect to Server…", sel!(connectToServer:), "k", CMD),
        ],
    );

    let window = submenu(
        mtm,
        &bar,
        "Window",
        vec![
            i("Minimize", sel!(performMiniaturize:), "m", CMD),
            i("Zoom", sel!(performZoom:), "", none),
            sep(mtm),
            i("Bring All to Front", sel!(arrangeInFront:), "", none),
        ],
    );
    let help = submenu(mtm, &bar, "Help", vec![]);

    let app = NSApplication::sharedApplication(mtm);
    app.setServicesMenu(Some(&services));
    app.setWindowsMenu(Some(&window));
    app.setHelpMenu(Some(&help));
    bar
}
