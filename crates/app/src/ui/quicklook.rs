//! Quick Look (Space / ⌘Y): the shared QLPreviewPanel shows the window's selection.
//! The window controller answers acceptsPreviewPanelControl: and hands the panel this source.

use super::util::file_url;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_foundation::{MainThreadMarker, NSInteger, NSObjectProtocol, NSURL};
use objc2_quick_look_ui::{QLPreviewItem, QLPreviewPanel, QLPreviewPanelDataSource};
use std::cell::RefCell;
use std::path::PathBuf;

#[derive(Default)]
pub struct SourceIvars {
    urls: RefCell<Vec<Retained<NSURL>>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "FerriteQuickLookSource"]
    #[ivars = SourceIvars]
    pub struct QuickLookSource;

    unsafe impl NSObjectProtocol for QuickLookSource {}

    unsafe impl QLPreviewPanelDataSource for QuickLookSource {
        #[unsafe(method(numberOfPreviewItemsInPreviewPanel:))]
        fn count(&self, _panel: Option<&QLPreviewPanel>) -> NSInteger {
            self.ivars().urls.borrow().len() as NSInteger
        }

        #[unsafe(method_id(previewPanel:previewItemAtIndex:))]
        fn item(
            &self,
            _panel: Option<&QLPreviewPanel>,
            index: NSInteger,
        ) -> Option<Retained<ProtocolObject<dyn QLPreviewItem>>> {
            self.item_at(index)
        }
    }
);

impl QuickLookSource {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(SourceIvars::default());
        // SAFETY: NSObject's init has this signature.
        unsafe { msg_send![super(this), init] }
    }

    fn item_at(&self, index: NSInteger) -> Option<Retained<ProtocolObject<dyn QLPreviewItem>>> {
        let url = self.ivars().urls.borrow().get(index as usize)?.clone();
        Some(ProtocolObject::from_retained(url))
    }

    pub fn set_items(&self, paths: &[PathBuf]) {
        *self.ivars().urls.borrow_mut() = paths.iter().map(|p| file_url(p)).collect();
    }
}

fn panel(mtm: MainThreadMarker) -> Option<Retained<QLPreviewPanel>> {
    // SAFETY: shared panel accessor on the main thread.
    unsafe { QLPreviewPanel::sharedPreviewPanel(mtm) }
}

pub fn is_open(mtm: MainThreadMarker) -> bool {
    // SAFETY: plain query on the main thread.
    let exists = unsafe { QLPreviewPanel::sharedPreviewPanelExists(mtm) };
    exists && panel(mtm).is_some_and(|p| p.isVisible())
}

/// Show or hide the panel (Finder's Space).
pub fn toggle(mtm: MainThreadMarker) {
    let Some(p) = panel(mtm) else { return };
    if p.isVisible() {
        p.orderOut(None);
    } else {
        p.makeKeyAndOrderFront(None);
    }
}

/// The panel found us in the responder chain: give it our items.
pub fn attach(p: &QLPreviewPanel, source: &QuickLookSource) {
    // SAFETY: the window controller keeps `source` alive while it controls the panel.
    unsafe {
        p.setDataSource(Some(ProtocolObject::from_ref(source)));
        p.reloadData();
    }
}

pub fn detach(p: &QLPreviewPanel) {
    // SAFETY: clearing the data source.
    unsafe { p.setDataSource(None) };
}

/// Selection changed while the panel is up: show the new items.
pub fn refresh(mtm: MainThreadMarker, source: &QuickLookSource, paths: &[PathBuf]) {
    source.set_items(paths);
    if is_open(mtm)
        && let Some(p) = panel(mtm)
    {
        // SAFETY: plain reload.
        unsafe { p.reloadData() };
    }
}

/// A window is closing: if the panel is showing its items, close the panel and drop the source.
pub fn release_if_ours(mtm: MainThreadMarker, source: Option<&QuickLookSource>) {
    let Some(source) = source else { return };
    // SAFETY: plain query on the main thread.
    if !unsafe { QLPreviewPanel::sharedPreviewPanelExists(mtm) } {
        return;
    }
    let Some(p) = panel(mtm) else { return };
    // SAFETY: reading the panel's (unretained) data source pointer for identity only.
    let ds = unsafe { p.dataSource() };
    let ours = ds.is_some_and(|d| {
        let d_ptr: *const objc2::runtime::ProtocolObject<dyn QLPreviewPanelDataSource> = &*d;
        d_ptr.cast::<u8>() == (source as *const QuickLookSource).cast::<u8>()
    });
    if ours {
        p.orderOut(None);
        detach(&p);
    }
}
