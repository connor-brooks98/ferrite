//! Small conversions shared across the UI.

use objc2::rc::Retained;
use objc2_foundation::{NSString, NSURL};
use std::path::{Path, PathBuf};

pub fn ns(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

pub fn file_url(p: &Path) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&ns(&p.to_string_lossy()))
}

pub fn url_path(u: &NSURL) -> Option<PathBuf> {
    u.path().map(|s| PathBuf::from(s.to_string()))
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// The name Finder shows for a folder ("Macintosh HD" for /, localized names, etc.).
pub fn display_name(p: &Path) -> String {
    let fm = objc2_foundation::NSFileManager::defaultManager();
    fm.displayNameAtPath(&ns(&p.to_string_lossy())).to_string()
}

/// Drop `obj` on a later turn of the main run loop. Used when an object must outlive the
/// AppKit callback that is currently running on it (e.g. windowWillClose:).
pub fn release_later<T: objc2::Message + 'static>(obj: Retained<T>) {
    let mtm = objc2_foundation::MainThreadMarker::new().expect("main thread");
    let bound = dispatch2::MainThreadBound::new(obj, mtm);
    // In a pool of its own: deallocating views autoreleases, and main-queue blocks run outside
    // AppKit's per-event pool.
    dispatch2::DispatchQueue::main()
        .exec_async(move || objc2::rc::autoreleasepool(|_| drop(bound)));
}

/// A simple warning alert (used for errors the user should see).
pub fn show_error(message: &str, info: &str) {
    let mtm = objc2_foundation::MainThreadMarker::new().expect("main thread");
    let alert = objc2_app_kit::NSAlert::new(mtm);
    alert.setAlertStyle(objc2_app_kit::NSAlertStyle::Warning);
    alert.setMessageText(&ns(message));
    alert.setInformativeText(&ns(info));
    alert.runModal();
}

thread_local! {
    static DEFAULTS: Retained<objc2_foundation::NSUserDefaults> = {
        use objc2::AllocAnyThread;
        use objc2_foundation::NSUserDefaults;
        if background_mode() {
            let suite = std::env::var("FERRITE_DEFAULTS_SUITE")
                .unwrap_or_else(|_| "com.ferrite.Ferrite.test".into());
            NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&ns(&suite)))
                .expect("a suite name other than the app's own")
        } else {
            NSUserDefaults::standardUserDefaults()
        }
    };
}

/// Ferrite's settings store. Background runs (automated checks, benchmarks) use their own
/// suite (`com.ferrite.Ferrite.test`, or `FERRITE_DEFAULTS_SUITE`) so they never read or
/// change the owner's settings.
pub fn defaults() -> Retained<objc2_foundation::NSUserDefaults> {
    DEFAULTS.with(|d| d.clone())
}

/// Background and test runs only: keep macOS from App-Napping this process for its whole life.
/// A background window is fully covered by others, so the system would otherwise throttle the
/// process (threads drop to the background band) and benchmarks would measure the nap.
pub fn hold_awake_for_tests() {
    use objc2_foundation::{NSActivityOptions, NSProcessInfo};
    static HELD: std::sync::Once = std::sync::Once::new();
    HELD.call_once(|| {
        let token = NSProcessInfo::processInfo().beginActivityWithOptions_reason(
            NSActivityOptions::UserInitiatedAllowingIdleSystemSleep,
            &ns("Ferrite background test run"),
        );
        // Held until the process exits: never ended.
        std::mem::forget(token);
    });
}

/// True when launched for automated checks: no activation, windows open behind others. This is
/// "test mode": the test driver only runs in it, and test-only path overrides only apply in it.
pub fn background_mode() -> bool {
    std::env::var_os("FERRITE_BACKGROUND").is_some_and(|v| v == "1")
}

/// A test-only path override (`FERRITE_TRASH_DIR`, `FERRITE_TOOLS_DIR`, …), honoured only in
/// test mode. In a normal run a stray variable is ignored (with a warning): these redirect what
/// Ferrite trashes, permanently deletes or rewrites.
pub fn test_override(key: &str) -> Option<std::path::PathBuf> {
    test_override_in(key, std::env::var_os(key), background_mode())
}

/// A per-process temp folder for test runs that were given no folder of their own: they must
/// never read or write the owner's real data (`name` keeps uses apart).
pub fn test_temp_dir(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("ferrite-test-{name}-{}", std::process::id()))
}

/// `test_override` with the variable's value and the mode given (unit-testable).
pub fn test_override_in(
    key: &str,
    value: Option<std::ffi::OsString>,
    test_mode: bool,
) -> Option<std::path::PathBuf> {
    let v = value.filter(|v| !v.is_empty())?;
    if test_mode {
        return Some(std::path::PathBuf::from(v));
    }
    eprintln!("Ferrite: ignoring {key} (test-only; set FERRITE_BACKGROUND=1 for test runs)");
    None
}
