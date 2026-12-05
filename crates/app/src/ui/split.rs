//! A split view controller whose thin dividers are easy to grab: AppKit takes drags (and shows
//! the resize cursor) only over the 1 pt line itself; this widens that zone to `GRAB` points,
//! as Finder does, while the drawn line stays thin. A divider next to a collapsed pane takes no
//! drags (the preview pane opens with the selection, not by dragging); a collapsed sidebar's does.

use crate::model::divider_grab_rect;
use objc2::rc::Retained;
use objc2::{MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSResponder, NSSplitView, NSSplitViewController, NSSplitViewItemBehavior, NSViewController,
};
use objc2_foundation::{MainThreadMarker, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize};

/// Width of a divider's drag zone in points.
pub const GRAB: f64 = 8.0;

define_class!(
    // SAFETY: NSSplitViewController supports subclassing; its delegate overrides call super.
    #[unsafe(super(NSSplitViewController, NSViewController, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FerriteGrabSplitController"]
    pub struct GrabSplitController;

    unsafe impl NSObjectProtocol for GrabSplitController {}

    impl GrabSplitController {
        #[unsafe(method(splitView:effectiveRect:forDrawnRect:ofDividerAtIndex:))]
        fn effective_rect(
            &self,
            sv: &NSSplitView,
            proposed: NSRect,
            drawn: NSRect,
            index: isize,
        ) -> NSRect {
            // SAFETY: NSSplitViewController implements this delegate method; same signature.
            let base: NSRect = unsafe {
                msg_send![super(self), splitView: sv, effectiveRect: proposed, forDrawnRect: drawn, ofDividerAtIndex: index]
            };
            effective(self, sv, base, drawn, index)
        }
    }
);

fn effective(c: &GrabSplitController, sv: &NSSplitView, base: NSRect, drawn: NSRect, index: isize) -> NSRect {
    let items = c.splitViewItems();
    // Only the preview pane (a plain item) is opened by selection rather than by dragging; a
    // collapsed sidebar can still be dragged back out from the edge.
    let collapsed = |i: isize| {
        (0..items.count() as isize).contains(&i) && {
            let it = items.objectAtIndex(i as usize);
            it.isCollapsed() && it.behavior() != NSSplitViewItemBehavior::Sidebar
        }
    };
    if collapsed(index) || collapsed(index + 1) {
        return NSRect::ZERO;
    }
    // Grow around the drawn line, never shrinking what AppKit already gives.
    let (x, y, w, h) = divider_grab_rect(
        (drawn.origin.x, drawn.origin.y, drawn.size.width, drawn.size.height),
        sv.isVertical(),
        GRAB,
    );
    let grown = NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
    if base.size.width * base.size.height > grown.size.width * grown.size.height {
        base
    } else {
        grown
    }
}

impl GrabSplitController {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
        // SAFETY: NSSplitViewController's plain init, as `NSSplitViewController::new` uses.
        unsafe { msg_send![super(this), init] }
    }

    /// Test driver: the drag zone of divider `index` (its width across the line, in points).
    pub fn test_grab_width(&self, index: isize) -> f64 {
        let sv = self.splitView();
        let subs = sv.subviews();
        if index < 0 || index as usize + 1 >= subs.count() {
            return 0.0;
        }
        let a = subs.objectAtIndex(index as usize).frame();
        let t = sv.dividerThickness();
        let drawn = if sv.isVertical() {
            NSRect::new(NSPoint::new(a.origin.x + a.size.width, 0.0), NSSize::new(t, sv.bounds().size.height))
        } else {
            NSRect::new(NSPoint::new(0.0, a.origin.y + a.size.height), NSSize::new(sv.bounds().size.width, t))
        };
        // SAFETY: calls the override above with a rect of the right type.
        let r: NSRect = unsafe {
            msg_send![self, splitView: &*sv, effectiveRect: drawn, forDrawnRect: drawn, ofDividerAtIndex: index]
        };
        if sv.isVertical() { r.size.width } else { r.size.height }
    }
}
