//! Quick Look thumbnails, generated off the main thread and cached (LRU, 500).
//! Cloud-only files are never thumbnailed: that would download them.

use super::util::file_url;
use crate::model::LruCache;
use dispatch2::{DispatchQueue, MainThreadBound};
use objc2::AnyThread;
use objc2::rc::Retained;
use objc2_app_kit::NSImage;
use objc2_foundation::{MainThreadMarker, NSError, NSSize};
use objc2_quick_look_thumbnailing::{
    QLThumbnailGenerationRequest, QLThumbnailGenerationRequestRepresentationTypes,
    QLThumbnailGenerator, QLThumbnailRepresentation,
};
use std::cell::RefCell;
use std::path::Path;
use std::time::SystemTime;

thread_local! {
    /// Bounded by decoded bytes (not entries): large thumbnails are up to 1024×1024 RGBA.
    static CACHE: RefCell<LruCache<String, Retained<NSImage>>> = RefCell::new(LruCache::with_budget(96 * 1024 * 1024));
}

/// Thumbnail sizes are bucketed so small slider moves reuse the cache.
fn bucket(size: f64) -> u32 {
    match size as u32 {
        0..=32 => 32,
        33..=64 => 64,
        65..=128 => 128,
        129..=256 => 256,
        _ => 512,
    }
}

fn key(path: &Path, modified: SystemTime, size: f64) -> String {
    let m = modified
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{}|{m}|{}", path.display(), bucket(size))
}

pub fn cached(path: &Path, modified: SystemTime, size: f64) -> Option<Retained<NSImage>> {
    CACHE.with(|c| c.borrow_mut().get(&key(path, modified, size)).cloned())
}

/// NSImage is safe to hand from Quick Look's queue to the main thread once created.
struct SendImage(Retained<NSImage>);
// SAFETY: the image is created by Quick Look and not mutated afterwards; we only read it on main.
unsafe impl Send for SendImage {}
impl SendImage {
    /// Consumes the wrapper (so closures capture all of it, not just the non-Send field).
    fn into_inner(self) -> Retained<NSImage> {
        self.0
    }
}

/// Ask Quick Look for a thumbnail. `done` runs on the main thread, only on success.
/// Returns immediately; does nothing for cloud-only files.
pub fn request(
    path: &Path,
    modified: SystemTime,
    size: f64,
    is_dataless: bool,
    done: impl FnOnce(Retained<NSImage>) + 'static,
) {
    if is_dataless {
        return;
    }
    let k = key(path, modified, size);
    if let Some(img) = CACHE.with(|c| c.borrow_mut().get(&k).cloned()) {
        done(img);
        return;
    }
    let mtm = MainThreadMarker::new().expect("main thread");
    // Shared so the (Fn) handler can hand it to the main queue; taken at most once.
    let done = std::sync::Arc::new(MainThreadBound::new(std::cell::Cell::new(Some(done)), mtm));
    let px = bucket(size) as f64;
    let cost = (px as usize * 2).pow(2) * 4; // @2x RGBA
    // SAFETY: valid file URL and size; Thumbnail representation only.
    let req = unsafe {
        QLThumbnailGenerationRequest::initWithFileAtURL_size_scale_representationTypes(
            QLThumbnailGenerationRequest::alloc(),
            &file_url(path),
            NSSize::new(px, px),
            2.0,
            QLThumbnailGenerationRequestRepresentationTypes::Thumbnail,
        )
    };
    let handler = block2::RcBlock::new(
        move |rep: *mut QLThumbnailRepresentation, _err: *mut NSError| {
            if rep.is_null() {
                return;
            }
            // SAFETY: Quick Look passes a valid representation for the duration of the call.
            let img = SendImage(unsafe { (*rep).NSImage() });
            let k = k.clone();
            let done = done.clone();
            // Called on a Quick Look queue: deliver on main, never blocking either side.
            DispatchQueue::main().exec_async(move || {
                let mtm = MainThreadMarker::new().expect("main");
                let img = img.into_inner();
                CACHE.with(|c| c.borrow_mut().put_sized(k, img.clone(), cost));
                if let Some(f) = done.get(mtm).take() {
                    f(img);
                }
            });
        },
    );
    // SAFETY: the shared generator is thread-safe; the handler is a valid block.
    unsafe {
        QLThumbnailGenerator::sharedGenerator()
            .generateBestRepresentationForRequest_completionHandler(&req, &handler)
    };
}
