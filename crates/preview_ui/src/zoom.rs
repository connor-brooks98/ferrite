//! The viewer's zoomable surface for images and SVG: a scroll view that, until the user zooms,
//! refits its content on every resize ("fit" mode), and a clip view that keeps content smaller
//! than the window centred (AppKit's default pins it to the bottom-left corner).

use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSClipView, NSEvent, NSResponder, NSScrollView, NSView};
use objc2_foundation::{MainThreadMarker, NSObject, NSObjectProtocol, NSRect, NSSize};
use std::cell::Cell;

/// The smallest magnification fit mode uses.
const FIT_FLOOR: f64 = 0.01;

/// The magnification that fits `content` (points) inside `viewport`, at most `max` and at least
/// `floor` (a hard floor, far below the pinch-zoom minimum: a huge image must still fit).
pub fn fit_magnification(viewport: (f64, f64), content: (f64, f64), floor: f64, max: f64) -> f64 {
    let min = floor;
    if content.0 <= 0.0 || content.1 <= 0.0 || viewport.0 <= 0.0 || viewport.1 <= 0.0 {
        return 1.0_f64.clamp(min, max);
    }
    (viewport.0 / content.0)
        .min(viewport.1 / content.1)
        .clamp(min, max)
}

/// Where the visible span (`visible` long, proposed at `proposed`) starts along one axis of a
/// document `doc` long: centred when the document is the shorter, else unchanged.
pub fn centred_origin(visible: f64, doc: f64, proposed: f64) -> f64 {
    if visible > doc { (doc - visible) / 2.0 } else { proposed }
}

define_class!(
    // SAFETY: NSClipView supports subclassing; the override calls super.
    #[unsafe(super(NSClipView, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FerriteCentringClipView"]
    pub struct CentringClipView;

    unsafe impl NSObjectProtocol for CentringClipView {}

    impl CentringClipView {
        #[unsafe(method(constrainBoundsRect:))]
        fn constrain(&self, proposed: NSRect) -> NSRect {
            // SAFETY: NSClipView's constrainBoundsRect: has this signature.
            let mut r: NSRect = unsafe { msg_send![super(self), constrainBoundsRect: proposed] };
            if let Some(doc) = self.documentView() {
                let d = doc.frame();
                r.origin.x = centred_origin(r.size.width, d.size.width, r.origin.x);
                r.origin.y = centred_origin(r.size.height, d.size.height, r.origin.y);
            }
            r
        }
    }
);

pub struct ZoomIvars {
    /// Refit on resize until the user zooms.
    fit: Cell<bool>,
    /// Size of the document view at magnification 1.
    content: Cell<NSSize>,
    min: Cell<f64>,
    /// Fit never magnifies past this (1 for bitmaps: no enlarging beyond their pixels).
    max_fit: Cell<f64>,
}

define_class!(
    // SAFETY: NSScrollView supports subclassing; overrides call super.
    #[unsafe(super(NSScrollView, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FerriteZoomScrollView"]
    #[ivars = ZoomIvars]
    pub struct ZoomScrollView;

    unsafe impl NSObjectProtocol for ZoomScrollView {}

    impl ZoomScrollView {
        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            // SAFETY: NSView's setFrameSize: has this signature.
            let _: () = unsafe { msg_send![super(self), setFrameSize: size] };
            if self.ivars().fit.get() {
                self.refit();
            }
        }

        #[unsafe(method(magnifyWithEvent:))]
        fn magnify_with_event(&self, event: &NSEvent) {
            self.ivars().fit.set(false);
            // SAFETY: NSScrollView handles pinch-zoom here.
            let _: () = unsafe { msg_send![super(self), magnifyWithEvent: event] };
        }

        #[unsafe(method(smartMagnifyWithEvent:))]
        fn smart_magnify_with_event(&self, event: &NSEvent) {
            self.ivars().fit.set(false);
            // SAFETY: NSScrollView handles the two-finger double tap here.
            let _: () = unsafe { msg_send![super(self), smartMagnifyWithEvent: event] };
        }
    }
);

impl ZoomScrollView {
    pub fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        content: NSSize,
        min: f64,
        max: f64,
        max_fit: f64,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ZoomIvars {
            fit: Cell::new(true),
            content: Cell::new(content),
            min: Cell::new(min),
            max_fit: Cell::new(max_fit),
        });
        // SAFETY: NSScrollView's designated initialiser.
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        let clip: Retained<CentringClipView> = {
            let c = CentringClipView::alloc(mtm).set_ivars(());
            // SAFETY: NSClipView's designated initialiser.
            unsafe { msg_send![super(c), initWithFrame: frame] }
        };
        this.setContentView(&clip);
        this.setAllowsMagnification(true);
        this.setMinMagnification(min);
        this.setMaxMagnification(max);
        this
    }

    /// Fit the content to the visible area (keeping it centred).
    pub fn refit(&self) {
        let iv = self.ivars();
        // Fit to the whole frame, not `contentSize`: with legacy (always-shown) scrollers, as
        // when a mouse is connected, `contentSize` excludes them, yet fitted content needs no
        // scrolling, so they auto-hide and the image would end up short and off-centre.
        let vp = self.frame().size;
        let c = iv.content.get();
        // A hair under an exact fit: rounding must never make the fitted content a fraction of a
        // point larger than the view, which would bring back a (legacy) scroller.
        let m = fit_magnification((vp.width, vp.height), (c.width, c.height), FIT_FLOOR, iv.max_fit.get())
            * (1.0 - 1e-6);
        // Fitting may need to go below the pinch-zoom minimum (e.g. a 48 MP photo in a small
        // window); the minimum follows it down, and never back above the configured one.
        self.setMinMagnification(m.min(iv.min.get()));
        if (self.magnification() - m).abs() > 1e-6 {
            self.setMagnification(m);
        }
    }

    pub fn is_fit(&self) -> bool {
        self.ivars().fit.get()
    }

    /// Fit mode on (refit now and on every resize) or off (the user's zoom stays).
    pub fn set_fit(&self, on: bool) {
        self.ivars().fit.set(on);
        if on {
            self.refit();
        }
    }
}

/// The viewer's zoom controls: leave fit mode on a scroll view made here (no-op otherwise).
pub fn set_fit(sv: &NSScrollView, on: bool) {
    if let Some(z) = sv.downcast_ref::<ZoomScrollView>() {
        z.set_fit(on);
    }
}

/// Whether `sv` is a zoom view still fitting its content to the window.
pub fn is_fit(sv: &NSScrollView) -> bool {
    sv.downcast_ref::<ZoomScrollView>().is_some_and(|z| z.is_fit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_shrinks_a_large_image_and_grows_with_the_window() {
        // The owner's 6048 × 8064 photo: it must fit even below the 0.1 pinch minimum.
        let small = fit_magnification((900.0, 600.0), (6048.0, 8064.0), FIT_FLOOR, 1.0);
        let big = fit_magnification((1800.0, 1200.0), (6048.0, 8064.0), FIT_FLOOR, 1.0);
        assert!((small - 600.0 / 8064.0).abs() < 1e-9);
        assert!((big - 2.0 * small).abs() < 1e-9, "doubles with the window");
    }

    #[test]
    fn fit_never_enlarges_past_max_and_respects_min() {
        assert_eq!(fit_magnification((2000.0, 2000.0), (100.0, 100.0), 0.1, 1.0), 1.0);
        assert_eq!(fit_magnification((2000.0, 2000.0), (100.0, 100.0), 0.1, 8.0), 8.0);
        assert_eq!(fit_magnification((10.0, 10.0), (100_000.0, 100.0), 0.01, 1.0), 0.01);
        assert_eq!(fit_magnification((10.0, 10.0), (0.0, 100.0), 0.1, 1.0), 1.0);
    }

    #[test]
    fn smaller_documents_are_centred_larger_ones_scroll_freely() {
        assert_eq!(centred_origin(1000.0, 600.0, 0.0), -200.0);
        assert_eq!(centred_origin(1000.0, 600.0, 123.0), -200.0);
        assert_eq!(centred_origin(500.0, 600.0, 42.0), 42.0);
        assert_eq!(centred_origin(600.0, 600.0, 0.0), 0.0);
    }
}
