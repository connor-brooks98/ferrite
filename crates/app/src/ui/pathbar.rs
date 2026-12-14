//! Bottom bar: a clickable path (NSPathControl) on the left, "N items, X available" on the right.

use super::util::{file_url, ns};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::sel;
use objc2_app_kit::{
    NSColor, NSControlSize, NSFont, NSLayoutConstraint, NSPathControl, NSPathStyle,
    NSProgressIndicator, NSProgressIndicatorStyle, NSTextField, NSView,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSByteCountFormatter, NSByteCountFormatterCountStyle, NSNumber,
    NSURLVolumeAvailableCapacityForImportantUsageKey,
};
use std::path::Path;

pub const BAR_HEIGHT: f64 = 24.0;

pub struct PathBar {
    pub view: Retained<NSView>,
    path: Retained<NSPathControl>,
    /// The right-click menu (its delegate fills it when it opens).
    menu: Retained<objc2_app_kit::NSMenu>,
    status: Retained<NSTextField>,
    /// The first scan's progress (hidden otherwise); its width goes to 0 while hidden.
    progress: Retained<NSProgressIndicator>,
    progress_width: Retained<NSLayoutConstraint>,
}

const PROGRESS_WIDTH: f64 = 120.0;

impl PathBar {
    /// `target` receives `pathClicked:` with the NSPathControl as sender.
    pub fn new(mtm: MainThreadMarker, target: &AnyObject) -> Self {
        let view = NSView::new(mtm);
        let path = NSPathControl::new(mtm);
        path.setPathStyle(NSPathStyle::Standard);
        path.setControlSize(NSControlSize::Small);
        path.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        // SAFETY: target implements pathClicked: and outlives the bar (both owned by the window).
        unsafe {
            path.setTarget(Some(target));
            path.setAction(Some(sel!(pathClicked:)));
        }
        let menu = objc2_app_kit::NSMenu::new(mtm);
        path.setMenu(Some(&menu));
        let status = NSTextField::labelWithString(&ns(""), mtm);
        status.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        status.setTextColor(Some(&NSColor::secondaryLabelColor()));
        let progress = NSProgressIndicator::new(mtm);
        progress.setStyle(NSProgressIndicatorStyle::Bar);
        progress.setControlSize(NSControlSize::Small);
        progress.setIndeterminate(false);
        progress.setMinValue(0.0);
        progress.setMaxValue(1.0);
        progress.setHidden(true);
        let progress_width = progress.widthAnchor().constraintEqualToConstant(0.0);
        let views: [&NSView; 3] = [&path, &progress, &status];
        for v in views {
            v.setTranslatesAutoresizingMaskIntoConstraints(false);
            view.addSubview(v);
        }
        path.setContentCompressionResistancePriority_forOrientation(
            250.0,
            objc2_app_kit::NSLayoutConstraintOrientation::Horizontal,
        );
        NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&[
            path.leadingAnchor()
                .constraintEqualToAnchor_constant(&view.leadingAnchor(), 8.0),
            path.centerYAnchor()
                .constraintEqualToAnchor(&view.centerYAnchor()),
            path.trailingAnchor()
                .constraintLessThanOrEqualToAnchor_constant(&progress.leadingAnchor(), -12.0),
            progress
                .trailingAnchor()
                .constraintEqualToAnchor_constant(&status.leadingAnchor(), -8.0),
            progress
                .centerYAnchor()
                .constraintEqualToAnchor(&view.centerYAnchor()),
            progress_width.clone(),
            status
                .trailingAnchor()
                .constraintEqualToAnchor_constant(&view.trailingAnchor(), -10.0),
            status
                .centerYAnchor()
                .constraintEqualToAnchor(&view.centerYAnchor()),
            view.heightAnchor().constraintEqualToConstant(BAR_HEIGHT),
        ]));
        Self { view, path, menu, status, progress, progress_width }
    }

    pub fn menu(&self) -> &objc2_app_kit::NSMenu {
        &self.menu
    }

    /// Whether `m` is this bar's right-click menu.
    pub fn owns_menu(&self, m: &objc2_app_kit::NSMenu) -> bool {
        std::ptr::eq(&*self.menu, m)
    }

    pub fn set_location(&self, p: &Path) {
        self.path.setURL(Some(&file_url(p)));
    }

    /// "58 items, 112.4 GB available" or "2 of 58 selected, 112.4 GB available".
    pub fn set_status(&self, count: usize, selected: usize, location: &Path) {
        let items = match (count, selected) {
            (n, 0) => format!("{n} item{}", if n == 1 { "" } else { "s" }),
            (n, s) => format!("{s} of {n} selected"),
        };
        let text = match free_space(location) {
            Some(free) => format!("{items}, {free} available"),
            None => items,
        };
        self.status.setStringValue(&ns(&text));
    }

    /// Add a note (e.g. "Indexing… 1,234 items") after the item count.
    pub fn append_status(&self, note: &str) {
        let cur = self.status.stringValue().to_string();
        self.status.setStringValue(&ns(&format!("{cur} — {note}")));
    }

    pub fn status_text(&self) -> String {
        self.status.stringValue().to_string()
    }

    /// Show the scan's progress bar at `fraction` (0…1), or hide it (None).
    pub fn set_progress(&self, fraction: Option<f64>) {
        match fraction {
            Some(f) => {
                self.progress.setDoubleValue(f);
                self.progress.setHidden(false);
                self.progress_width.setConstant(PROGRESS_WIDTH);
            }
            None => {
                self.progress.setHidden(true);
                self.progress_width.setConstant(0.0);
            }
        }
    }

    /// The progress bar's value while shown (background checks).
    pub fn progress_value(&self) -> Option<f64> {
        (!self.progress.isHidden()).then(|| self.progress.doubleValue())
    }
}

/// Free bytes on the volume holding `p` from statvfs: instant, but without purgeable space.
fn plain_available(p: &Path) -> Option<u64> {
    let c = std::ffi::CString::new(p.as_os_str().as_encoded_bytes()).ok()?;
    // SAFETY: statvfs fills the zeroed struct for a valid NUL-terminated path.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statvfs(c.as_ptr(), &mut st) } == 0)
        .then(|| st.f_bavail as u64 * st.f_frsize as u64)
}

/// Space available for important usage on the volume holding `p` (purgeable space counts as
/// available, as in Finder and System Settings). It can ask the cache-delete daemon, which takes
/// tens of milliseconds, so the disk tools call it off the main thread.
pub(super) fn important_available(p: &Path) -> Option<u64> {
    let url = file_url(p);
    let mut out: Option<Retained<AnyObject>> = None;
    // SAFETY: valid resource key; the value is an NSNumber.
    unsafe {
        url.getResourceValue_forKey_error(
            &mut out,
            NSURLVolumeAvailableCapacityForImportantUsageKey,
        )
    }
    .ok()?;
    u64::try_from(out?.downcast::<NSNumber>().ok()?.longLongValue()).ok()
}

/// What the bottom bar shows, without ever waiting on the cache-delete daemon: that call can
/// take seconds while the disk is busy (the first scan, a big copy) and the bar redraws on every
/// index update, which froze the whole window. The first answer for a volume is the plain
/// free-space figure; the real one is fetched on a background thread, kept for
/// `FREE_SPACE_TTL`, and the bar is redrawn when it arrives.
fn free_space(p: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    const FREE_SPACE_TTL: Duration = Duration::from_secs(30);
    // Per volume (device id): when it was fetched (None while a fetch runs) and the value.
    type Entry = (u64, Option<Instant>, Option<u64>);
    static CACHE: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

    let dev = std::fs::metadata(p).ok()?.dev();
    let mut cache = CACHE.lock().unwrap();
    let i = match cache.iter().position(|e| e.0 == dev) {
        Some(i) => i,
        None => {
            let stale = Instant::now().checked_sub(FREE_SPACE_TTL).unwrap_or_else(Instant::now);
            cache.push((dev, Some(stale), None));
            cache.len() - 1
        }
    };
    if cache[i].1.is_some_and(|t| t.elapsed() >= FREE_SPACE_TTL) {
        cache[i].1 = None; // a fetch is now running
        let path = p.to_path_buf();
        std::thread::spawn(move || {
            let v = important_available(&path);
            if let Some(e) = CACHE.lock().unwrap().iter_mut().find(|e| e.0 == dev) {
                let changed = e.2 != v;
                *e = (dev, Some(Instant::now()), v);
                if changed {
                    dispatch2::DispatchQueue::main().exec_async(super::window::refresh_all_status);
                }
            }
        });
    }
    let n = cache[i].2.or_else(|| plain_available(p))?;
    drop(cache);
    Some(
        NSByteCountFormatter::stringFromByteCount_countStyle(
            n as i64,
            NSByteCountFormatterCountStyle::File,
        )
        .to_string(),
    )
}
