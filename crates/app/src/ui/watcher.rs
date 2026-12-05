//! Live updates for the folder a window shows, from FSEvents (file-level events).
//! Only changes directly inside the folder count — FSEvents is recursive, and reloading for every
//! change deep below (e.g. under ~/Library while showing Home) would churn constantly.

use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained, MainThreadBound};
use objc2::rc::Retained;
use objc2_core_foundation::CFArray;
use objc2_core_services as fse;
use objc2_foundation::{MainThreadMarker, NSArray, NSString};
use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::Arc;

/// What happened, as far as the window cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// Something inside the folder was created, deleted, renamed or modified.
    Contents,
    /// The folder itself was deleted, renamed or its volume went away.
    RootGone,
}

type ChangeHandler = Arc<MainThreadBound<Box<dyn Fn(Change)>>>;

struct Ctx {
    root: PathBuf,
    on_change: ChangeHandler,
}

/// Watches one folder until dropped.
pub struct FolderWatcher {
    stream: fse::FSEventStreamRef,
    ctx: *mut Ctx,
    _queue: DispatchRetained<DispatchQueue>,
}

impl FolderWatcher {
    pub fn watch(path: &Path, on_change: Box<dyn Fn(Change)>) -> Option<Self> {
        let mtm = MainThreadMarker::new().expect("main thread");
        let ctx = Box::into_raw(Box::new(Ctx {
            root: path.to_path_buf(),
            on_change: Arc::new(MainThreadBound::new(on_change, mtm)),
        }));
        // NSArray<NSString> is toll-free bridged to CFArray<CFString>.
        let paths: Retained<NSArray<NSString>> =
            NSArray::from_retained_slice(&[NSString::from_str(&path.to_string_lossy())]);
        // SAFETY: toll-free bridging; `paths` outlives the create call.
        let cf_paths: &CFArray = unsafe { &*(Retained::as_ptr(&paths) as *const CFArray) };
        let mut context = fse::FSEventStreamContext {
            version: 0,
            info: ctx.cast(),
            retain: None,
            release: None,
            copyDescription: None,
        };
        let flags = fse::kFSEventStreamCreateFlagFileEvents
            | fse::kFSEventStreamCreateFlagNoDefer
            | fse::kFSEventStreamCreateFlagWatchRoot;
        // SAFETY: valid callback, context (ctx lives until Drop) and CFArray of CFStrings.
        let stream = unsafe {
            fse::FSEventStreamCreate(
                None,
                Some(callback),
                &mut context,
                cf_paths,
                SINCE_NOW,
                0.1,
                flags,
            )
        };
        if stream.is_null() {
            // SAFETY: ctx came from Box::into_raw above and was never shared.
            drop(unsafe { Box::from_raw(ctx) });
            return None;
        }
        let queue = DispatchQueue::new("ferrite.watcher", DispatchQueueAttr::SERIAL);
        // SAFETY: stream is valid; the queue outlives the stream (dropped after it in Drop).
        unsafe {
            fse::FSEventStreamSetDispatchQueue(stream, Some(&queue));
            fse::FSEventStreamStart(stream);
        }
        Some(Self {
            stream,
            ctx,
            _queue: queue,
        })
    }
}

impl Drop for FolderWatcher {
    fn drop(&mut self) {
        // SAFETY: stop → invalidate → release is the documented teardown; after invalidate no
        // callback runs, so freeing ctx is safe.
        unsafe {
            fse::FSEventStreamStop(self.stream);
            fse::FSEventStreamInvalidate(self.stream);
            fse::FSEventStreamRelease(self.stream);
            // A callback may already be running on the watcher queue; let it finish before
            // freeing the context it reads.
            self._queue.exec_sync(|| {});
            drop(Box::from_raw(self.ctx));
        }
    }
}

/// kFSEventStreamEventIdSinceNow
const SINCE_NOW: fse::FSEventStreamEventId = u64::MAX;

unsafe extern "C-unwind" fn callback(
    _stream: fse::ConstFSEventStreamRef,
    info: *mut c_void,
    n: usize,
    paths: NonNull<c_void>,
    flags: NonNull<fse::FSEventStreamEventFlags>,
    _ids: NonNull<fse::FSEventStreamEventId>,
) {
    // SAFETY: FSEvents passes our context and n C-string paths / flags (no UseCFTypes flag).
    let ctx = unsafe { &*(info as *const Ctx) };
    let paths = unsafe { std::slice::from_raw_parts(paths.as_ptr() as *const *const c_char, n) };
    let flags = unsafe { std::slice::from_raw_parts(flags.as_ptr(), n) };
    let mut change = None;
    for (p, f) in paths.iter().zip(flags) {
        if f & fse::kFSEventStreamEventFlagRootChanged != 0 {
            change = Some(Change::RootGone);
            break;
        }
        // SAFETY: each path is a valid NUL-terminated string for the duration of the callback.
        let path = PathBuf::from(unsafe { CStr::from_ptr(*p) }.to_string_lossy().into_owned());
        if path.parent() == Some(ctx.root.as_path()) || path == ctx.root {
            change = Some(Change::Contents);
        }
    }
    if let Some(c) = change {
        let cb = ctx.on_change.clone();
        DispatchQueue::main().exec_async(move || {
            let mtm = MainThreadMarker::new().expect("main");
            (cb.get(mtm))(c);
        });
    }
}
