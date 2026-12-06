use super::util::home;
use super::window::BrowserWindowController;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSApplication, NSApplicationDelegate};
use objc2_foundation::{MainThreadMarker, NSNotification, NSObjectProtocol};
use std::cell::RefCell;
use std::path::PathBuf;

#[derive(Default)]
pub struct AppDelegateIvars {
    windows: RefCell<Vec<Retained<BrowserWindowController>>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "FerriteAppDelegate"]
    #[ivars = AppDelegateIvars]
    pub struct FerriteAppDelegate;

    unsafe impl NSObjectProtocol for FerriteAppDelegate {}

    unsafe impl NSApplicationDelegate for FerriteAppDelegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _n: &NSNotification) {
            // Test mode with a stand-in Trash: Move to Trash goes there too, never to the real
            // Trash (stand_in_trash() is None outside test mode).
            if let Some(d) = super::disk_tools::stand_in_trash() {
                fs_core::use_stand_in_trash(&d);
            }
            super::prefs::apply_appearance(self.mtm());
            self.new_window(None);
            super::index_service::start();
            self.observe_volumes();
            super::testdriver::start_if_requested(self);
            super::index_service::maybe_prompt_full_disk_access(self.mtm());
            super::quick_panel::install(self.mtm());
            super::updater::check_if_due();
            // FERRITE_BACKGROUND=1 (used for automated checks) never steals focus.
            if !super::util::background_mode() {
                let app = NSApplication::sharedApplication(self.mtm());
                #[allow(deprecated)]
                app.activateIgnoringOtherApps(true);
            }
        }

        /// Like Finder: closing the last window keeps Ferrite running (for the search hotkey).
        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn should_terminate_after_last_window_closed(&self, _app: &NSApplication) -> bool {
            false
        }

        /// Quitting mid-copy: cancel running operations and quit once they've cleaned up.
        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _app: &NSApplication) -> objc2_app_kit::NSApplicationTerminateReply {
            self.terminate_reply()
        }

        /// Clicking the Dock icon with no windows open opens one (where Settings says).
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn should_handle_reopen(&self, _app: &NSApplication, has_visible: bool) -> bool {
            if !has_visible {
                self.new_window(None);
            }
            true
        }
    }

    impl FerriteAppDelegate {
        #[unsafe(method(volumeMounted:))]
        fn volume_mounted(&self, n: &NSNotification) {
            if let Some(p) = volume_path(n) {
                super::index_service::add_volume(p);
            }
        }

        #[unsafe(method(volumeUnmounted:))]
        fn volume_unmounted(&self, n: &NSNotification) {
            if let Some(p) = volume_path(n) {
                super::quick_panel::QuickPanel::drop_volume(self.mtm(), &p);
                super::index_service::remove_volume(p);
            }
        }

        #[unsafe(method(newWindow:))]
        fn new_window_action(&self, _sender: Option<&AnyObject>) {
            // Where Settings › General says new windows open.
            self.new_window(None);
        }

        /// View ▸ Double-Click Opens in Ferrite Viewer: an app-wide setting, so it works with
        /// no browser window in front.
        #[unsafe(method(toggleDoubleClickViewer:))]
        fn toggle_double_click_viewer(&self, _sender: Option<&AnyObject>) {
            super::prefs::save_double_click_viewer(!super::prefs::load_double_click_viewer());
        }

        #[unsafe(method(showSettings:))]
        fn show_settings(&self, _sender: Option<&AnyObject>) {
            super::settings::show(self.mtm());
        }

        /// Ferrite ▸ Check for Updates…: Settings › Updates, checking now.
        #[unsafe(method(checkForUpdates:))]
        fn check_for_updates(&self, _sender: Option<&AnyObject>) {
            super::settings::show_updates(self.mtm());
            super::updater::check(false);
        }

        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, item: &objc2_app_kit::NSMenuItem) -> bool {
            if item.action() == Some(objc2::sel!(toggleDoubleClickViewer:)) {
                item.setState(if super::prefs::load_double_click_viewer() { 1 } else { 0 });
            }
            true
        }
    }
);

impl FerriteAppDelegate {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(AppDelegateIvars::default());
        // SAFETY: NSObject's init has this signature.
        unsafe { msg_send![super(this), init] }
    }

    fn terminate_reply(&self) -> objc2_app_kit::NSApplicationTerminateReply {
        // Cancel running copies and let them remove their partial data (bounded wait; a single
        // APFS clone of a huge folder can't be interrupted, so don't wait forever).
        if super::ops_queue::busy() {
            super::ops_queue::cancel_and_wait(std::time::Duration::from_secs(5));
        }
        objc2_app_kit::NSApplicationTerminateReply::TerminateNow
    }

    fn observe_volumes(&self) {
        let nc = objc2_app_kit::NSWorkspace::sharedWorkspace().notificationCenter();
        // SAFETY: the selectors exist on self, which lives for the whole app.
        unsafe {
            nc.addObserver_selector_name_object(
                self,
                objc2::sel!(volumeMounted:),
                Some(objc2_app_kit::NSWorkspaceDidMountNotification),
                None,
            );
            nc.addObserver_selector_name_object(
                self,
                objc2::sel!(volumeUnmounted:),
                Some(objc2_app_kit::NSWorkspaceDidUnmountNotification),
                None,
            );
        }
    }

    /// The app delegate of the running app (Ferrite always installs one).
    pub fn shared(mtm: MainThreadMarker) -> Retained<Self> {
        let app = NSApplication::sharedApplication(mtm);
        let d = app.delegate().expect("app delegate installed");
        // SAFETY: the only delegate Ferrite installs is FerriteAppDelegate.
        unsafe { Retained::cast_unchecked(d) }
    }

    pub fn new_window(&self, at: Option<PathBuf>) -> Retained<BrowserWindowController> {
        let first = self.ivars().windows.borrow().is_empty();
        let at = at.unwrap_or_else(|| {
            let last = super::prefs::load_last_folder();
            super::prefs::load_new_window_at().folder(&home(), last.as_deref())
        });
        let c = BrowserWindowController::new(self.mtm(), at, first);
        self.ivars().windows.borrow_mut().push(c.clone());
        c.show();
        c
    }

    /// Called by a window controller when its window closes.
    pub fn forget_window(&self, c: &BrowserWindowController) {
        self.ivars()
            .windows
            .borrow_mut()
            .retain(|w| !std::ptr::eq(&**w, c));
    }

    pub fn windows(&self) -> Vec<Retained<BrowserWindowController>> {
        self.ivars().windows.borrow().clone()
    }

    pub fn key_window_controller(&self) -> Option<Retained<BrowserWindowController>> {
        let windows = self.ivars().windows.borrow();
        windows
            .iter()
            .find(|c| c.window().isKeyWindow())
            .cloned()
            .or_else(|| windows.last().cloned())
    }
}

fn volume_path(n: &NSNotification) -> Option<PathBuf> {
    let info = n.userInfo()?;
    let url = info.objectForKey(&super::util::ns("NSWorkspaceVolumeURLKey"))?;
    let url = url.downcast::<objc2_foundation::NSURL>().ok()?;
    super::util::url_path(&url)
}
