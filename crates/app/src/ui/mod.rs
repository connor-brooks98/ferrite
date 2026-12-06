//! AppKit UI. This layer only translates between AppKit and `model` / `fs_core`.

mod app_delegate;
mod cell_render;
mod content;
mod context_menu;
mod disk_tools;
mod dragdrop;
mod gallery_view;
mod get_info;
mod icon_view;
mod index_service;
mod list_view;
mod menu;
mod ops_queue;
mod pathbar;
mod preview_pane;
mod prefs;
mod quick_panel;
mod quicklook;
mod results;
mod search_bar;
mod settings;
mod share;
mod sidebar;
mod split;
mod testdriver;
mod thumbnails;
mod ring_view;
mod tool_window;
mod toolbar;
mod updater;
mod util;
pub mod viewer;
mod viewer_link;
mod volumes;
mod watcher;
mod window;

use objc2::runtime::ProtocolObject;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
use objc2_foundation::MainThreadMarker;

pub use app_delegate::FerriteAppDelegate;
pub use window::BrowserWindowController;

pub fn run() {
    let mtm = MainThreadMarker::new().expect("Ferrite must start on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    let delegate = FerriteAppDelegate::new(mtm);
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    app.setMainMenu(Some(&menu::build_main_menu(mtm)));
    app.run();
    drop(delegate);
}
