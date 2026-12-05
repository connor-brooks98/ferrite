//! The bar under the toolbar while searching: scope (This Mac / folder), one chip per filter
//! (click to remove), a Filters menu, the system-files checkbox and "N results in X ms".

use super::util::ns;
use objc2::rc::{Retained, Weak};
use objc2::runtime::AnyObject;
use objc2::sel;
use objc2_app_kit::{
    NSBezelStyle, NSButton, NSColor, NSControlSize, NSFont, NSLayoutConstraint,
    NSSegmentSwitchTracking, NSSegmentedControl, NSStackView, NSStackViewGravity, NSTextField,
};
use objc2_foundation::{MainThreadMarker, NSArray, NSEdgeInsets, NSString};

pub const BAR_HEIGHT: f64 = 30.0;

/// Filters offered by mouse (label, the words they stand for in the search text).
pub const FILTERS: &[(&str, &str)] = &[
    ("PDFs", "pdfs"),
    ("Images", "images"),
    ("Videos", "videos"),
    ("Documents", "documents"),
    ("Applications", "apps"),
    ("Folders", "folders"),
    ("Archives", "archives"),
    ("Over 100 MB", "over 100 mb"),
    ("Over 1 GB", "over 1 gb"),
    ("Modified today", "modified today"),
    ("Modified this week", "modified this week"),
    ("Added today", "added today"),
    ("Created this year", "created this year"),
];

pub struct SearchBar {
    pub view: Retained<NSStackView>,
    scope: Retained<NSSegmentedControl>,
    chips: Retained<NSStackView>,
    include: Retained<NSButton>,
    count: Retained<NSTextField>,
    height: Retained<NSLayoutConstraint>,
    /// Weak: the window owns the bar, so a strong reference would keep the window alive.
    target: Weak<AnyObject>,
}

impl SearchBar {
    /// `target` receives `searchScope:`, `removeSearchChip:` (sender tag = chip index),
    /// `searchFilters:` and `toggleSearchSystem:`.
    pub fn new(mtm: MainThreadMarker, target: &AnyObject) -> Self {
        let labels = NSArray::from_retained_slice(&[ns("This Mac"), ns("Folder")]);
        // SAFETY: target implements the actions and outlives the bar (both owned by the window).
        let scope = unsafe {
            NSSegmentedControl::segmentedControlWithLabels_trackingMode_target_action(
                &labels,
                NSSegmentSwitchTracking::SelectOne,
                Some(target),
                Some(sel!(searchScope:)),
                mtm,
            )
        };
        scope.setControlSize(NSControlSize::Small);
        scope.setSelectedSegment(0);
        let chips = NSStackView::new(mtm);
        chips.setSpacing(4.0);
        // SAFETY: as above.
        let filters = unsafe {
            NSButton::buttonWithTitle_target_action(
                &ns("Filters ▾"),
                Some(target),
                Some(sel!(searchFilters:)),
                mtm,
            )
        };
        filters.setBezelStyle(NSBezelStyle::Badge);
        filters.setControlSize(NSControlSize::Small);
        // SAFETY: as above.
        let include = unsafe {
            NSButton::checkboxWithTitle_target_action(
                &ns("Include system & library files"),
                Some(target),
                Some(sel!(toggleSearchSystem:)),
                mtm,
            )
        };
        include.setControlSize(NSControlSize::Small);
        include.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        let count = NSTextField::labelWithString(&ns(""), mtm);
        count.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        count.setTextColor(Some(&NSColor::secondaryLabelColor()));
        let view = NSStackView::new(mtm);
        view.setSpacing(10.0);
        view.setEdgeInsets(NSEdgeInsets {
            top: 0.0,
            left: 10.0,
            bottom: 0.0,
            right: 10.0,
        });
        view.addView_inGravity(&scope, NSStackViewGravity::Leading);
        view.addView_inGravity(&chips, NSStackViewGravity::Leading);
        view.addView_inGravity(&filters, NSStackViewGravity::Leading);
        // SAFETY: as above.
        let save = unsafe {
            NSButton::buttonWithTitle_target_action(
                &ns("Save"),
                Some(target),
                Some(sel!(saveSearch:)),
                mtm,
            )
        };
        save.setControlSize(NSControlSize::Small);
        view.addView_inGravity(&count, NSStackViewGravity::Trailing);
        view.addView_inGravity(&save, NSStackViewGravity::Trailing);
        view.addView_inGravity(&include, NSStackViewGravity::Trailing);
        let height = view.heightAnchor().constraintEqualToConstant(0.0);
        height.setActive(true);
        view.setHidden(true);
        Self {
            view,
            scope,
            chips,
            include,
            count,
            height,
            target: Weak::new(target),
        }
    }

    pub fn set_visible(&self, on: bool) {
        self.view.setHidden(!on);
        self.height.setConstant(if on { BAR_HEIGHT } else { 0.0 });
    }

    /// Second scope button: the folder the search started in.
    pub fn set_folder_name(&self, name: &str) {
        self.scope.setLabel_forSegment(&ns(&format!("“{name}”")), 1);
    }

    pub fn set_scope_folder(&self, folder: bool) {
        self.scope.setSelectedSegment(if folder { 1 } else { 0 });
    }

    pub fn set_include_system(&self, on: bool) {
        self.include.setState(if on { 1 } else { 0 });
    }

    pub fn set_chips(&self, labels: &[String]) {
        for v in self.chips.arrangedSubviews().iter() {
            self.chips.removeView(&v);
        }
        let mtm = MainThreadMarker::new().expect("main thread");
        let Some(target) = self.target.load() else {
            return;
        };
        for (i, l) in labels.iter().enumerate() {
            // SAFETY: the window implements removeSearchChip: and outlives the chip.
            let b = unsafe {
                NSButton::buttonWithTitle_target_action(
                    &NSString::from_str(&format!("{l}  ×")),
                    Some(&target),
                    Some(sel!(removeSearchChip:)),
                    mtm,
                )
            };
            b.setBezelStyle(NSBezelStyle::Badge);
            b.setControlSize(NSControlSize::Small);
            b.setTag(i as isize);
            b.setToolTip(Some(&ns("Remove this filter")));
            self.chips.addArrangedSubview(&b);
        }
    }

    pub fn set_count(&self, text: &str) {
        self.count.setStringValue(&ns(text));
    }

    pub fn count_text(&self) -> String {
        self.count.stringValue().to_string()
    }
}

/// The bar above the list while the Trash is shown: "Trash" and, right-aligned, an Empty Trash
/// button (disabled while the Trash is empty), like Finder's.
pub struct TrashBar {
    pub view: Retained<NSStackView>,
    button: Retained<NSButton>,
    height: Retained<NSLayoutConstraint>,
}

impl TrashBar {
    /// `target` receives `emptyTrash:` (which asks for confirmation first).
    pub fn new(mtm: MainThreadMarker, target: &AnyObject) -> Self {
        let title = NSTextField::labelWithString(&ns("Trash"), mtm);
        title.setFont(Some(&NSFont::boldSystemFontOfSize(12.0)));
        // SAFETY: target implements emptyTrash: and outlives the bar (both owned by the window).
        let button = unsafe {
            NSButton::buttonWithTitle_target_action(
                &ns("Empty Trash"),
                Some(target),
                Some(sel!(emptyTrash:)),
                mtm,
            )
        };
        button.setControlSize(NSControlSize::Small);
        button.setEnabled(false);
        let view = NSStackView::new(mtm);
        view.setSpacing(10.0);
        view.setEdgeInsets(NSEdgeInsets {
            top: 0.0,
            left: 12.0,
            bottom: 0.0,
            right: 12.0,
        });
        view.addView_inGravity(&title, NSStackViewGravity::Leading);
        view.addView_inGravity(&button, NSStackViewGravity::Trailing);
        let height = view.heightAnchor().constraintEqualToConstant(0.0);
        height.setActive(true);
        view.setHidden(true);
        Self {
            view,
            button,
            height,
        }
    }

    pub fn set_visible(&self, on: bool) {
        self.view.setHidden(!on);
        self.height.setConstant(if on { BAR_HEIGHT + 6.0 } else { 0.0 });
    }

    /// Enabled only while the Trash holds something.
    pub fn set_has_items(&self, any: bool) {
        self.button.setEnabled(any);
    }

    pub fn shown(&self) -> bool {
        !self.view.isHidden()
    }

    pub fn enabled(&self) -> bool {
        self.button.isEnabled()
    }

    pub fn title(&self) -> String {
        self.button.title().to_string()
    }

    /// Test driver: press the button the way a click does (does nothing when disabled/hidden).
    /// Whether it was pressed.
    pub fn press(&self) -> bool {
        let live = self.shown() && self.enabled();
        if live {
            // SAFETY: a nil sender; the target's emptyTrash: takes an optional sender.
            unsafe { self.button.performClick(None) };
        }
        live
    }
}
