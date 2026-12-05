//! The Large Files map: one ring for the current folder. Each child is an arc (rounded ends,
//! small gaps, system colors so it fits light and dark mode); the center shows the folder (or
//! the hovered item). Holds only what's on screen; the window drops it on close.

use super::tool_window::ToolWindowController;
use super::util::ns;
use disktools::RingSeg;
use objc2::rc::{Retained, Weak};
use objc2::runtime::AnyObject;
use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSBezierPath, NSColor, NSEvent, NSFont, NSLineCapStyle, NSMenu, NSMutableParagraphStyle,
    NSStringDrawing, NSTextAlignment, NSTrackingArea, NSTrackingAreaOptions, NSView,
};
use objc2_foundation::{MainThreadMarker, NSDictionary, NSPoint, NSRect, NSSize, NSString};
use std::cell::{Cell, RefCell};

/// What one arc shows.
#[derive(Clone, Debug)]
pub struct Arc {
    pub seg: RingSeg,
    pub name: String,
    pub size: String,
    pub share: String,
    pub color: usize,
}

/// The text in the middle: title, big number, caption.
#[derive(Clone, Debug, Default)]
pub struct Center {
    pub title: String,
    pub big: String,
    pub caption: String,
}

pub struct RingIvars {
    arcs: RefCell<Vec<Arc>>,
    center: RefCell<Center>,
    hover: Cell<Option<usize>>,
    /// 0..1 while the ring sweeps in after a folder change.
    sweep: Cell<f64>,
    sweep_gen: Cell<u64>,
    owner: RefCell<Option<Weak<ToolWindowController>>>,
}

define_class!(
    // SAFETY: NSView subclass; drawing and events only on the main thread; no Drop impl.
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[name = "FerriteRingView"]
    #[ivars = RingIvars]
    pub struct RingView;

    impl RingView {
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _e: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            self.draw();
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, e: &NSEvent) {
            let (dx, dy) = self.offset(e);
            let (inner, _) = self.radii();
            if (dx * dx + dy * dy).sqrt() < inner {
                self.with_owner(|o| o.ring_center_clicked());
            } else if let Some(i) = self.hit(dx, dy) {
                self.with_owner(|o| o.ring_clicked(i));
            }
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, e: &NSEvent) {
            let (dx, dy) = self.offset(e);
            let i = self.hit(dx, dy);
            if i != self.ivars().hover.get() {
                self.set_hover(i);
            }
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _e: &NSEvent) {
            self.set_hover(None);
        }

        #[unsafe(method_id(menuForEvent:))]
        fn menu_for_event(&self, e: &NSEvent) -> Option<Retained<NSMenu>> {
            let (dx, dy) = self.offset(e);
            self.hit(dx, dy).and_then(|i| self.owner().and_then(|o| o.ring_menu(i)))
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            for t in self.trackingAreas().iter() {
                self.removeTrackingArea(&t);
            }
            let opts = NSTrackingAreaOptions::MouseMoved
                | NSTrackingAreaOptions::MouseEnteredAndExited
                | NSTrackingAreaOptions::ActiveAlways
                | NSTrackingAreaOptions::InVisibleRect;
            // SAFETY: self owns the area (removed above on every update).
            let area = unsafe {
                NSTrackingArea::initWithRect_options_owner_userInfo(
                    NSTrackingArea::alloc(),
                    NSRect::ZERO,
                    opts,
                    Some(self),
                    None,
                )
            };
            self.addTrackingArea(&area);
            // SAFETY: calling the superclass implementation.
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
        }
    }
);

/// A pleasant set of system colors (they adapt to light/dark mode and accessibility settings).
fn palette(i: usize) -> Retained<NSColor> {
    match i % 10 {
        0 => NSColor::systemBlueColor(),
        1 => NSColor::systemPurpleColor(),
        2 => NSColor::systemPinkColor(),
        3 => NSColor::systemOrangeColor(),
        4 => NSColor::systemTealColor(),
        5 => NSColor::systemIndigoColor(),
        6 => NSColor::systemGreenColor(),
        7 => NSColor::systemYellowColor(),
        8 => NSColor::systemMintColor(),
        _ => NSColor::systemCyanColor(),
    }
}

/// The color for a segment: consistent per name; "Other" is grey.
pub fn color_index(name: &str) -> usize {
    name.bytes()
        .fold(2166136261u32, |h, b| (h ^ b as u32).wrapping_mul(16777619)) as usize
}

pub fn color_for(arc: &Arc) -> Retained<NSColor> {
    if arc.seg.child.is_none() {
        NSColor::systemGrayColor()
    } else {
        palette(arc.color)
    }
}

impl RingView {
    pub fn new(mtm: MainThreadMarker, owner: &ToolWindowController) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RingIvars {
            arcs: RefCell::new(Vec::new()),
            center: RefCell::new(Center::default()),
            hover: Cell::new(None),
            sweep: Cell::new(1.0),
            sweep_gen: Cell::new(0),
            owner: RefCell::new(Some(Weak::from(owner))),
        });
        // SAFETY: NSView's designated initializer.
        unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] }
    }

    fn owner(&self) -> Option<Retained<ToolWindowController>> {
        self.ivars().owner.borrow().as_ref().and_then(|w| w.load())
    }

    fn with_owner(&self, f: impl FnOnce(&ToolWindowController)) {
        if let Some(o) = self.owner() {
            f(&o);
        }
    }

    /// New contents; the ring sweeps in.
    pub fn set_ring(&self, arcs: Vec<Arc>, center: Center) {
        *self.ivars().arcs.borrow_mut() = arcs;
        *self.ivars().center.borrow_mut() = center;
        self.ivars().hover.set(None);
        self.animate_in();
    }

    pub fn clear(&self) {
        self.ivars().arcs.borrow_mut().clear();
        *self.ivars().center.borrow_mut() = Center::default();
        self.setNeedsDisplay(true);
    }

    pub fn arcs(&self) -> std::cell::Ref<'_, Vec<Arc>> {
        self.ivars().arcs.borrow()
    }

    pub fn center_text(&self) -> Center {
        self.ivars().center.borrow().clone()
    }

    pub fn set_hover(&self, i: Option<usize>) {
        self.ivars().hover.set(i);
        self.setNeedsDisplay(true);
        self.with_owner(|o| o.ring_hover(i));
    }

    fn animate_in(&self) {
        let generation = self.ivars().sweep_gen.get() + 1;
        self.ivars().sweep_gen.set(generation);
        self.ivars().sweep.set(0.0);
        self.step(generation);
    }

    fn step(&self, generation: u64) {
        if self.ivars().sweep_gen.get() != generation {
            return;
        }
        let s = (self.ivars().sweep.get() + 0.08).min(1.0);
        self.ivars().sweep.set(s);
        self.setNeedsDisplay(true);
        if s < 1.0 {
            let weak = Weak::from(self);
            let bound = dispatch2::MainThreadBound::new(weak, self.mtm());
            let when = dispatch2::DispatchTime::NOW.time(16_000_000);
            let _ = dispatch2::DispatchQueue::main().after(when, move || {
                let mtm = MainThreadMarker::new().expect("main");
                if let Some(v) = bound.into_inner(mtm).load() {
                    v.step(generation);
                }
            });
        }
    }

    /// (inner, outer) hit radii and the ring's geometry.
    fn geometry(&self) -> (NSPoint, f64, f64) {
        let b = self.bounds();
        let c = NSPoint::new(b.size.width / 2.0, b.size.height / 2.0);
        let outer = (b.size.width.min(b.size.height) / 2.0 - 14.0).max(20.0);
        let thick = (outer * 0.2).clamp(12.0, 38.0);
        (c, outer, thick)
    }

    fn radii(&self) -> (f64, f64) {
        let (_, outer, thick) = self.geometry();
        (outer - thick - 4.0, outer + 4.0)
    }

    /// Offset from the center with y growing downward (what the layout's hit test expects).
    fn offset(&self, e: &NSEvent) -> (f64, f64) {
        let p = self.convertPoint_fromView(e.locationInWindow(), None);
        let (c, _, _) = self.geometry();
        (p.x - c.x, c.y - p.y)
    }

    pub fn hit(&self, dx: f64, dy: f64) -> Option<usize> {
        let (inner, outer) = self.radii();
        let segs: Vec<RingSeg> = self.ivars().arcs.borrow().iter().map(|a| a.seg.clone()).collect();
        disktools::ring_hit(&segs, inner, outer, dx, dy)
    }

    fn attrs(&self, font: Retained<NSFont>, color: Retained<NSColor>) -> Retained<NSDictionary<NSString, AnyObject>> {
        let para = NSMutableParagraphStyle::new();
        para.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingMiddle);
        para.setAlignment(NSTextAlignment::Center);
        // SAFETY: AppKit's attribute name constants.
        let keys: [&NSString; 3] = unsafe {
            [
                objc2_app_kit::NSFontAttributeName,
                objc2_app_kit::NSParagraphStyleAttributeName,
                objc2_app_kit::NSForegroundColorAttributeName,
            ]
        };
        let vals: [&AnyObject; 3] = [font.as_ref(), para.as_ref(), color.as_ref()];
        NSDictionary::from_slices(&keys, &vals)
    }

    fn draw(&self) {
        let (c, outer, thick) = self.geometry();
        let mid = outer - thick / 2.0;
        let arcs = self.ivars().arcs.borrow();
        let hover = self.ivars().hover.get();
        let sweep = self.ivars().sweep.get();
        // A faint track under the arcs.
        let track = NSBezierPath::bezierPath();
        track.appendBezierPathWithArcWithCenter_radius_startAngle_endAngle(c, mid, 0.0, 360.0);
        track.setLineWidth(thick);
        NSColor::quaternaryLabelColor().setStroke();
        track.stroke();
        let cap_deg = (thick / 2.0 / mid).to_degrees();
        for (i, a) in arcs.iter().enumerate() {
            let start = a.seg.start * sweep;
            let end = a.seg.end * sweep;
            let span = end - start;
            if span <= 0.05 {
                continue;
            }
            let round = span > 2.0 * cap_deg + 0.5 && arcs.len() > 1;
            let (s, e) = if round { (start + cap_deg, end - cap_deg) } else { (start, end) };
            let path = NSBezierPath::bezierPath();
            // Our angles run clockwise from 12 o'clock; AppKit's run counter-clockwise from 3.
            path.appendBezierPathWithArcWithCenter_radius_startAngle_endAngle_clockwise(
                c,
                mid,
                90.0 - s,
                90.0 - e,
                true,
            );
            let hot = hover == Some(i);
            path.setLineWidth(if hot { thick + 6.0 } else { thick });
            path.setLineCapStyle(if round { NSLineCapStyle::Round } else { NSLineCapStyle::Butt });
            let mut color = color_for(a);
            if hot {
                color = color
                    .blendedColorWithFraction_ofColor(0.2, &NSColor::whiteColor())
                    .unwrap_or(color);
            }
            // A soft glow in the segment's own color.
            objc2_app_kit::NSGraphicsContext::saveGraphicsState_class();
            let glow = objc2_app_kit::NSShadow::new();
            glow.setShadowBlurRadius(if hot { 10.0 } else { 6.0 });
            glow.setShadowColor(Some(&color.colorWithAlphaComponent(0.45)));
            glow.set();
            color.setStroke();
            path.stroke();
            objc2_app_kit::NSGraphicsContext::restoreGraphicsState_class();
        }
        // The middle: the hovered item, or the folder.
        let center = match hover.and_then(|i| arcs.get(i)) {
            Some(a) => Center {
                title: a.name.clone(),
                big: a.size.clone(),
                caption: a.share.clone(),
            },
            None => self.ivars().center.borrow().clone(),
        };
        let w = ((mid - thick / 2.0) * 1.6).max(40.0);
        let x = c.x - w / 2.0;
        let draw = |text: &str, y: f64, h: f64, font: Retained<NSFont>, color: Retained<NSColor>| {
            let attrs = self.attrs(font, color);
            // SAFETY: attrs holds valid values for these keys.
            unsafe { ns(text).drawInRect_withAttributes(NSRect::new(NSPoint::new(x, y), NSSize::new(w, h)), Some(&attrs)) };
        };
        let big = (thick * 0.9).clamp(16.0, 30.0);
        draw(&center.title, c.y + big * 0.55, 18.0, NSFont::systemFontOfSize(13.0), NSColor::secondaryLabelColor());
        draw(&center.big, c.y - big * 0.6, big + 6.0, NSFont::boldSystemFontOfSize(big), NSColor::labelColor());
        draw(&center.caption, c.y - big * 0.6 - 18.0, 16.0, NSFont::systemFontOfSize(11.0), NSColor::secondaryLabelColor());
    }
}
