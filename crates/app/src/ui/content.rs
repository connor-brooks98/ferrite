//! What every content view (list, icon, gallery) offers the window, plus background loading.

use dispatch2::{DispatchQoS, DispatchQueue, GlobalQueueIdentifier, MainThreadBound};
use fs_core::Entry;
use objc2::rc::Retained;
use objc2_app_kit::NSView;
use objc2_foundation::MainThreadMarker;
use std::path::PathBuf;
use std::sync::Arc;

/// (paths, destination folder or None for the shown folder, allowed operations, perform) → shown op.
pub type DropHandler = Box<
    dyn Fn(
        Vec<PathBuf>,
        Option<PathBuf>,
        objc2_app_kit::NSDragOperation,
        bool,
    ) -> objc2_app_kit::NSDragOperation,
>;

/// Callbacks a content view uses to talk back to its window.
pub struct ContentCallbacks {
    /// Open these items (double-click, ⌘↓).
    pub open: Box<dyn Fn(Vec<PathBuf>)>,
    /// The user clicked a column header: (sort key, ascending).
    pub sort: Box<dyn Fn(fs_core::SortKey, bool)>,
    /// Selection changed (for the status bar and the gallery).
    pub selection_changed: Box<dyn Fn()>,
    /// A drag hovers (`perform` false) or drops (`perform` true) file paths onto `dest`
    /// (None = the folder being shown). `allowed` is what the drag source permits.
    /// Returns the operation shown to the user (None to refuse).
    pub drop: DropHandler,
    /// Inline rename finished: (item, new name).
    pub rename: Box<dyn Fn(PathBuf, String)>,
}

pub trait ContentView {
    fn view(&self) -> Retained<NSView>;
    fn show(&self, entries: Arc<Vec<Entry>>, show_hidden: bool);
    fn selection(&self) -> Vec<PathBuf>;
    fn select(&self, paths: &[PathBuf]);
    /// Give keyboard focus to the view.
    fn focus(&self);
    /// A right-click is opening the context menu. Selects the clicked item if it isn't selected
    /// already; returns whether the click was on an item (vs empty space).
    fn context_click(&self) -> bool;
    /// Attach the window's (delegate-driven) context menu.
    fn set_menu(&self, menu: &objc2_app_kit::NSMenu);
    /// Start inline renaming of `path`; false if this view can't (the window then asks).
    fn begin_rename(&self, path: &std::path::Path) -> bool;
    /// How far the content is scrolled (the clip view's origin), so a folder can be reopened
    /// at the same spot.
    fn scroll_offset(&self) -> Option<f64> {
        find_scroll_view(&self.view()).map(|s| s.contentView().bounds().origin.y)
    }
    /// Scroll back to `y` (clamped to the end of the content).
    fn set_scroll_offset(&self, y: f64) {
        let root = self.view();
        root.layoutSubtreeIfNeeded();
        let Some(scroll) = find_scroll_view(&root) else { return };
        let clip = scroll.contentView();
        if let Some(doc) = scroll.documentView() {
            doc.layoutSubtreeIfNeeded();
        }
        let doc_h = scroll.documentView().map_or(0.0, |d| d.frame().size.height);
        let max = (doc_h - clip.bounds().size.height).max(0.0);
        let mut at = clip.bounds().origin;
        at.y = y.min(max);
        clip.scrollToPoint(at);
        scroll.reflectScrolledClipView(&clip);
    }
}

/// The scroll view holding the main content: `v` itself or the first one below it.
pub fn find_scroll_view(v: &NSView) -> Option<Retained<objc2_app_kit::NSScrollView>> {
    use objc2::Message;
    if let Some(s) = v.downcast_ref::<objc2_app_kit::NSScrollView>() {
        return Some(s.retain());
    }
    v.subviews().iter().find_map(|c| find_scroll_view(&c))
}

/// Run `work` on a background queue, then `done` with its result on the main thread.
pub fn in_background<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(T) + 'static,
) {
    let mtm = MainThreadMarker::new().expect("main thread");
    let done = MainThreadBound::new(done, mtm);
    let q = DispatchQueue::global_queue(GlobalQueueIdentifier::QualityOfService(
        DispatchQoS::UserInitiated,
    ));
    q.exec_async(move || {
        let result = work();
        DispatchQueue::main().exec_async(move || {
            // Main-queue blocks run outside AppKit's per-event autorelease pool.
            objc2::rc::autoreleasepool(|_| {
                let mtm = MainThreadMarker::new().expect("main queue runs on the main thread");
                (done.into_inner(mtm))(result);
            })
        });
    });
}
