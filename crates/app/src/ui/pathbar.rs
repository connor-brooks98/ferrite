//! Bottom bar: a clickable path (NSPathControl) on the left, "N items, X available" on the right.

use super::util::{file_url, ns};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::sel;
use objc2_app_kit::{
    NSColor, NSControlSize, NSFont, NSLayoutConstraint, NSPathControl, NSPathStyle, NSTextField,
    NSView,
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
    status: Retained<NSTextField>,
}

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
        let status = NSTextField::labelWithString(&ns(""), mtm);
        status.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        status.setTextColor(Some(&NSColor::secondaryLabelColor()));
        let views: [&NSView; 2] = [&path, &status];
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
                .constraintLessThanOrEqualToAnchor_constant(&status.leadingAnchor(), -12.0),
            status
                .trailingAnchor()
                .constraintEqualToAnchor_constant(&view.trailingAnchor(), -10.0),
            status
                .centerYAnchor()
                .constraintEqualToAnchor(&view.centerYAnchor()),
            view.heightAnchor().constraintEqualToConstant(BAR_HEIGHT),
        ]));
        Self { view, path, status }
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

fn free_space(p: &Path) -> Option<String> {
    let n = important_available(p)?;
    Some(
        NSByteCountFormatter::stringFromByteCount_countStyle(
            n as i64,
            NSByteCountFormatterCountStyle::File,
        )
        .to_string(),
    )
}
