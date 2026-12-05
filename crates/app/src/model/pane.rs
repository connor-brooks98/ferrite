//! Window layout rules for the preview pane and the split-view dividers.

/// Whether the preview pane should be open: the feature is on (eye button / ⇧⌘P), the view is
/// not the gallery (it has its own preview), and a file is selected. `files` counts the selected
/// items that are not folders (callers may stop counting at 2). Folders alone never open it. One
/// file opens it; a larger selection with files keeps an open pane (showing the count) but does
/// not open a closed one.
pub fn pane_wanted(feature_on: bool, gallery: bool, files: usize, open_now: bool) -> bool {
    if !feature_on || gallery {
        return false;
    }
    match files {
        0 => false,
        1 => true,
        _ => open_now,
    }
}

/// The rectangle that takes mouse drags for a divider drawn at `drawn` (x, y, width, height):
/// at least `min` points across, centred on the drawn line. `vertical` is NSSplitView's
/// `isVertical` (panes side by side, so the divider is a vertical line).
pub fn divider_grab_rect(drawn: (f64, f64, f64, f64), vertical: bool, min: f64) -> (f64, f64, f64, f64) {
    let (x, y, w, h) = drawn;
    if vertical {
        if w >= min {
            return drawn;
        }
        (x + w / 2.0 - min / 2.0, y, min, h)
    } else {
        if h >= min {
            return drawn;
        }
        (x, y + h / 2.0 - min / 2.0, w, min)
    }
}

/// Whether the pane is opening or closing, so the widths seen meanwhile are not saved as the
/// user's. Each open/close gets a generation; only the latest one's end clears the state (a
/// close interrupted by an open finishes first and must not end the open's motion).
#[derive(Debug, Default)]
pub struct PaneMotion {
    generation: u64,
    active: Option<u64>,
}

impl PaneMotion {
    /// A new open or close starts (superseding any running one); returns its generation.
    pub fn begin(&mut self) -> u64 {
        self.generation += 1;
        self.active = Some(self.generation);
        self.generation
    }

    /// The open or close `generation` finished.
    pub fn end(&mut self, generation: u64) {
        if self.active == Some(generation) {
            self.active = None;
        }
    }

    pub fn moving(&self) -> bool {
        self.active.is_some()
    }
}
