//! Whole-volume FSEvents stream with event-id resume. Each batch is reduced to the folders that
//! changed (de-duplicated); lost history is reported so the index can rescan.

use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::rc::Retained;
use objc2_core_foundation::CFArray;
use objc2_core_services as fse;
use objc2_foundation::{NSArray, NSString};
use std::collections::BTreeSet;
use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum WatchEvent {
    /// Something directly inside this folder changed.
    DirChanged(PathBuf),
    /// FSEvents coalesced too much: rescan this folder and everything below it.
    MustRescan(PathBuf),
    /// FSEvents dropped events in a burst (kernel/user dropped, or must-scan on the root): the
    /// index may miss some changes; refresh it later, when the disk is quiet.
    EventsDropped,
    /// The resume point is gone (ids wrapped, history purged): rescan the volume.
    HistoryLost,
    /// The watched root itself was moved or deleted.
    RootChanged,
    /// Every change recorded since the resume point has been delivered (catch-up finished).
    HistoryDone,
}

/// kFSEventStreamEventIdSinceNow
pub const SINCE_NOW: u64 = u64::MAX;

const MUST_SCAN_SUBDIRS: u32 = 0x0000_0001;
const USER_DROPPED: u32 = 0x0000_0002;
const KERNEL_DROPPED: u32 = 0x0000_0004;
const EVENT_IDS_WRAPPED: u32 = 0x0000_0008;
const HISTORY_DONE: u32 = 0x0000_0010;
const ROOT_CHANGED: u32 = 0x0000_0020;
const ITEM_IS_DIR: u32 = 0x0002_0000;

struct Ctx {
    root: PathBuf,
    /// Changes under these folders are dropped (they aren't in the index either).
    exclude: Vec<PathBuf>,
    tx: Sender<WatchEvent>,
    last_id: Arc<AtomicU64>,
}

pub struct VolumeWatcher {
    stream: fse::FSEventStreamRef,
    ctx: *mut Ctx,
    queue: DispatchRetained<DispatchQueue>,
    last_id: Arc<AtomicU64>,
}

// SAFETY: the stream and context are only touched on creation/drop and from the stream's own
// serial queue; the watcher can be owned by the index service thread.
unsafe impl Send for VolumeWatcher {}

impl VolumeWatcher {
    /// Watch everything under `root`, replaying events since `since` (or `SINCE_NOW`).
    pub fn start(root: &Path, since: u64, tx: Sender<WatchEvent>) -> Option<Self> {
        Self::start_excluding(root, since, Vec::new(), tx)
    }

    /// Like `start`, ignoring changes under `exclude` (the scan's excluded folders).
    pub fn start_excluding(
        root: &Path,
        since: u64,
        exclude: Vec<PathBuf>,
        tx: Sender<WatchEvent>,
    ) -> Option<Self> {
        let last_id = Arc::new(AtomicU64::new(if since == SINCE_NOW {
            current_event_id()
        } else {
            since
        }));
        let ctx = Box::into_raw(Box::new(Ctx {
            root: root.to_path_buf(),
            exclude,
            tx,
            last_id: last_id.clone(),
        }));
        let paths: Retained<NSArray<NSString>> =
            NSArray::from_retained_slice(&[NSString::from_str(&root.to_string_lossy())]);
        // SAFETY: NSArray<NSString> is toll-free bridged to CFArray; `paths` outlives the call.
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
        // SAFETY: valid callback/context; ctx lives until Drop.
        let stream = unsafe {
            fse::FSEventStreamCreate(
                None,
                Some(callback),
                &mut context,
                cf_paths,
                since,
                0.5,
                flags,
            )
        };
        if stream.is_null() {
            // SAFETY: never shared.
            drop(unsafe { Box::from_raw(ctx) });
            return None;
        }
        let queue = DispatchQueue::new("ferrite.index.watch", DispatchQueueAttr::SERIAL);
        // SAFETY: stream is valid; the queue outlives it.
        unsafe {
            fse::FSEventStreamSetDispatchQueue(stream, Some(&queue));
            fse::FSEventStreamStart(stream);
        }
        Some(VolumeWatcher {
            stream,
            ctx,
            queue,
            last_id,
        })
    }

    /// The newest event id applied (store it as the index's resume point).
    pub fn last_event_id(&self) -> u64 {
        self.last_id.load(Ordering::Acquire)
    }
}

impl Drop for VolumeWatcher {
    fn drop(&mut self) {
        // SAFETY: stop → invalidate → release; then drain the queue so no callback is still
        // using the context before it's freed.
        unsafe {
            fse::FSEventStreamStop(self.stream);
            fse::FSEventStreamInvalidate(self.stream);
            fse::FSEventStreamRelease(self.stream);
            self.queue.exec_sync(|| {});
            drop(Box::from_raw(self.ctx));
        }
    }
}

/// The current FSEvents id for this machine (resume point for a fresh index).
pub fn current_event_id() -> u64 {
    // SAFETY: plain query.
    unsafe { fse::FSEventsGetCurrentEventId() }
}

unsafe extern "C-unwind" fn callback(
    _stream: fse::ConstFSEventStreamRef,
    info: *mut c_void,
    n: usize,
    paths: NonNull<c_void>,
    flags: NonNull<fse::FSEventStreamEventFlags>,
    ids: NonNull<fse::FSEventStreamEventId>,
) {
    // SAFETY: FSEvents passes our context and n C-string paths / flags / ids.
    let ctx = unsafe { &*(info as *const Ctx) };
    let paths = unsafe { std::slice::from_raw_parts(paths.as_ptr() as *const *const c_char, n) };
    let flags = unsafe { std::slice::from_raw_parts(flags.as_ptr(), n) };
    let ids = unsafe { std::slice::from_raw_parts(ids.as_ptr(), n) };
    let mut changed = BTreeSet::new();
    let mut history_done = false;
    for i in 0..n {
        // SAFETY: each path is a valid NUL-terminated string during the callback.
        let p = PathBuf::from(
            unsafe { CStr::from_ptr(paths[i]) }
                .to_string_lossy()
                .into_owned(),
        );
        match classify_event(flags[i], &p, &ctx.root, &ctx.exclude) {
            Some(WatchEvent::DirChanged(d)) => {
                changed.insert(d);
            }
            Some(WatchEvent::HistoryDone) => history_done = true,
            Some(ev) => {
                let _ = ctx.tx.send(ev);
            }
            None => {}
        }
        ctx.last_id.fetch_max(ids[i], Ordering::AcqRel);
    }
    for d in changed {
        let _ = ctx.tx.send(WatchEvent::DirChanged(d));
    }
    if history_done {
        let _ = ctx.tx.send(WatchEvent::HistoryDone);
    }
}

/// What one FSEvents record means for the index (None: nothing to do).
pub fn classify_event(f: u32, p: &Path, root: &Path, exclude: &[PathBuf]) -> Option<WatchEvent> {
    if f & EVENT_IDS_WRAPPED != 0 {
        Some(WatchEvent::HistoryLost)
    } else if f & ROOT_CHANGED != 0 {
        Some(WatchEvent::RootChanged)
    } else if f & HISTORY_DONE != 0 {
        Some(WatchEvent::HistoryDone)
    } else if f & (USER_DROPPED | KERNEL_DROPPED) != 0 {
        Some(WatchEvent::EventsDropped)
    } else if is_excluded(p, exclude) {
        None // not indexed: nothing to update
    } else if f & MUST_SCAN_SUBDIRS != 0 {
        Some(if p == root {
            WatchEvent::EventsDropped
        } else {
            WatchEvent::MustRescan(p.to_path_buf())
        })
    } else {
        // A file event names the item; its folder is what needs re-listing. A created or
        // removed folder also changes its parent.
        let dir = if f & ITEM_IS_DIR != 0 && p == root {
            p.to_path_buf()
        } else {
            p.parent().map(Path::to_path_buf).unwrap_or_else(|| p.to_path_buf())
        };
        dir.starts_with(root).then_some(WatchEvent::DirChanged(dir))
    }
}

/// The id of the FSEvents history database of the volume holding `root`. It changes when
/// that history is reset or the disk was changed on another Mac; then saved event ids are
/// meaningless and the index must be rebuilt.
pub fn fsevents_db_uuid(root: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let dev = std::fs::metadata(root).ok()?.dev();
    // SAFETY: plain FSEvents/CF calls; the returned objects are owned (CFRetained).
    let uuid = unsafe { fse::FSEventsCopyUUIDForDevice(dev as _) }?;
    objc2_core_foundation::CFUUID::new_string(None, Some(&uuid)).map(|s| s.to_string())
}

/// True if `p` is inside one of the excluded folders.
pub fn is_excluded(p: &Path, exclude: &[PathBuf]) -> bool {
    exclude.iter().any(|e| p.starts_with(e))
}

/// Collapse a batch of events before applying it: repeats go, and a folder change inside a
/// folder that is being rescanned anyway goes. Order is otherwise kept.
pub fn dedupe_events(evs: Vec<WatchEvent>) -> Vec<WatchEvent> {
    let rescans: Vec<PathBuf> = evs
        .iter()
        .filter_map(|e| match e {
            WatchEvent::MustRescan(p) => Some(p.clone()),
            _ => None,
        })
        .collect();
    let mut seen = std::collections::HashSet::new();
    evs.into_iter()
        .filter(|e| match e {
            WatchEvent::DirChanged(p) => !rescans.iter().any(|r| p.starts_with(r)),
            _ => true,
        })
        .filter(|e| seen.insert(e.clone()))
        .collect()
}
