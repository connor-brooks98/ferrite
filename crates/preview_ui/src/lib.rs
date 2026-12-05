//! AppKit side of Ferrite's preview: renderer registry, async cancellable rendering, panic guard.

mod apple;
pub mod pages;
pub mod scene;
mod tables;
pub mod textview;
pub mod zoom;

use dispatch2::{DispatchQoS, DispatchQueue, GlobalQueueIdentifier, MainThreadBound};
use objc2::rc::Retained;
use objc2_app_kit::NSView;
use objc2_foundation::MainThreadMarker;
use preview::{Cancel, Error, Kind};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::Ordering;

/// Posted (object: the view) when a shown preview switches what it displays, e.g. the Office
/// viewer's Pages/Reading tabs, so the viewer can refresh its tools.
pub const CONTENT_CHANGED: &str = "FerritePreviewContentChanged";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    Pane,
    Viewer,
}

pub struct Request {
    pub path: PathBuf,
    pub kind: Kind,
    pub purpose: Purpose,
    /// Points available.
    pub size: (f64, f64),
    pub dark: bool,
}

/// Label/value pairs shown under the pane preview.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts(pub Vec<(String, String)>);

/// Work done off the main thread; turned into a view on the main thread.
pub trait Prepared: Send {
    fn facts(&self) -> Facts;
    fn into_view(self: Box<Self>, mtm: MainThreadMarker) -> Retained<NSView>;
    /// Set when the picked renderer handed the file to another one (e.g. a broken SVG to
    /// Quick Look); `None` means the picked renderer drew it.
    fn renderer(&self) -> Option<&'static str> {
        None
    }
}

pub trait Renderer: Sync {
    fn name(&self) -> &'static str;
    fn supports(&self, kind: &Kind, purpose: Purpose) -> bool;
    fn prepare(&self, req: &Request, cancel: &Cancel) -> Result<Box<dyn Prepared>, Error>;
}

/// First match wins; the Quick Look fallback supports everything and is last.
static REGISTRY: &[&dyn Renderer] = &[
    &apple::Image,
    &apple::Svg,
    &apple::PdfRenderer,
    &textview::Markdown,
    &textview::Text,
    &tables::Csv,
    &tables::Archive,
    &tables::Font,
    &apple::Office,
    &apple::MediaRenderer,
    &scene::Scene,
    &apple::QuickLook,
];

pub fn pick(kind: &Kind, purpose: Purpose) -> &'static dyn Renderer {
    REGISTRY
        .iter()
        .copied()
        .find(|r| r.supports(kind, purpose))
        .expect("quicklook supports every kind")
}

pub enum Rendered {
    View {
        view: Retained<NSView>,
        facts: Facts,
        renderer: &'static str,
    },
    Failed(String),
}

const FAILED: &str = "Can't preview this file";

/// Whether a renderer may open `path`: a regular file or a folder (packages), after following
/// symlinks. A FIFO, socket or device is never opened (it could block a worker for ever).
#[doc(hidden)]
pub fn openable(path: &std::path::Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() || m.is_dir())
}

/// `prepare` inside a panic guard. `Err("")` means cancelled (deliver nothing).
#[doc(hidden)]
pub fn prepare_guarded(
    r: &dyn Renderer,
    req: &Request,
    cancel: &Cancel,
) -> Result<Box<dyn Prepared>, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err(String::new());
    }
    match catch_unwind(AssertUnwindSafe(|| r.prepare(req, cancel))) {
        Ok(Ok(p)) => Ok(p),
        Ok(Err(Error::Cancelled)) => Err(String::new()),
        Ok(Err(_)) | Err(_) => Err(FAILED.into()),
    }
}

/// Whether a finished preparation should reach `done`.
#[doc(hidden)]
pub fn should_deliver(result: &Result<Box<dyn Prepared>, String>, cancel: &Cancel) -> bool {
    if cancel.load(Ordering::Relaxed) {
        return false;
    }
    !matches!(result, Err(e) if e.is_empty())
}

/// Prepare on a background queue, build the view on the main thread, then call `done`.
/// Nothing is delivered if `cancel` is set by then.
pub fn render(
    req: Request,
    cancel: Cancel,
    mtm: MainThreadMarker,
    done: impl FnOnce(Rendered) + 'static,
) {
    let done = MainThreadBound::new(done, mtm);
    let q = DispatchQueue::global_queue(GlobalQueueIdentifier::QualityOfService(
        DispatchQoS::UserInitiated,
    ));
    q.exec_async(move || {
        let renderer = pick(&req.kind, req.purpose);
        let result = if openable(&req.path) {
            prepare_guarded(renderer, &req, &cancel)
        } else {
            Err(FAILED.into())
        };
        // In a pool of its own: main-queue blocks run outside AppKit's per-event autorelease
        // pool, so what building the view (and dropping the one it replaces) autoreleases would
        // otherwise live until the next user event, which a background viewer may not get.
        DispatchQueue::main().exec_async(move || {
            objc2::rc::autoreleasepool(|_| {
                let mtm = MainThreadMarker::new().expect("main queue runs on the main thread");
                let done = done.into_inner(mtm);
                if !should_deliver(&result, &cancel) {
                    return;
                }
                match result {
                    Ok(p) => {
                        let facts = p.facts();
                        let name = p.renderer().unwrap_or(renderer.name());
                        let view = p.into_view(mtm);
                        done(Rendered::View {
                            view,
                            facts,
                            renderer: name,
                        });
                    }
                    Err(msg) => done(Rendered::Failed(msg)),
                }
            })
        });
    });
}
