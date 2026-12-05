//! File operations off the main thread: one serial queue for the whole app, a progress panel for
//! anything slower than a second (with Cancel), Finder's conflict sheet, and one shared undo log.

use super::util::{background_mode, ns};
use dispatch2::{
    DispatchQueue, DispatchQueueAttr, DispatchRetained, DispatchTime, MainThreadBound,
};
use fs_core::{
    ConflictChoice, CopyControl, DropOp, FsError, UndoLog, UndoRecord, copy_item_ctl, link_item,
    move_item_ctl,
};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertSecondButtonReturn, NSBackingStoreType, NSButton,
    NSPanel, NSProgressIndicator, NSProgressIndicatorStyle, NSTextField, NSWindowStyleMask,
};
use objc2_foundation::{MainThreadMarker, NSObjectProtocol, NSPoint, NSRect, NSSize};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

thread_local! {
    static UNDO: RefCell<UndoLog> = RefCell::new(UndoLog::default());
    static QUEUE: DispatchRetained<DispatchQueue> = DispatchQueue::new("ferrite.fileops", DispatchQueueAttr::SERIAL);
}

/// Shared between the worker and the progress panel.
pub struct Job {
    cancel: AtomicBool,
    done: AtomicBool,
    bytes: AtomicU64,
    /// Filled in by the worker (walking big trees must not block the main thread).
    total: AtomicU64,
    label: String,
}

thread_local! {
    /// Jobs still running (main thread). Quitting cancels them and waits for cleanup.
    static ACTIVE: RefCell<Vec<Arc<Job>>> = const { RefCell::new(Vec::new()) };
}

/// Operations whose worker hasn't finished yet (updated from the worker thread itself, so it can
/// be waited on while the main thread is busy quitting).
static RUNNING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// True while any file operation is still running.
pub fn busy() -> bool {
    RUNNING.load(Ordering::Acquire) > 0
}

/// Quitting: cancel everything and give workers up to `limit` to clean up their partial copies.
pub fn cancel_and_wait(limit: std::time::Duration) {
    cancel_all();
    let start = std::time::Instant::now();
    while busy() && start.elapsed() < limit {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Ask every running operation to stop (they remove their partial copies).
pub fn cancel_all() {
    ACTIVE.with(|a| {
        a.borrow()
            .iter()
            .for_each(|j| j.cancel.store(true, Ordering::Relaxed))
    });
}

/// Total bytes of the items (symlinks count as themselves). Used for the progress bar.
fn total_size(paths: &[PathBuf]) -> u64 {
    fn walk(p: &Path) -> u64 {
        match std::fs::symlink_metadata(p) {
            Ok(m) if m.is_dir() => std::fs::read_dir(p)
                .map(|rd| rd.flatten().map(|e| walk(&e.path())).sum())
                .unwrap_or(0),
            Ok(m) => m.len(),
            Err(_) => 0,
        }
    }
    paths.iter().map(|p| walk(p)).sum()
}

fn verb(op: DropOp) -> &'static str {
    match op {
        DropOp::Move => "Moving",
        DropOp::Copy => "Copying",
        DropOp::Link => "Making aliases for",
    }
}

/// Start `op` for `sources` into `dest`. Returns immediately; results arrive via FSEvents.
pub fn submit(op: DropOp, sources: Vec<PathBuf>, dest: PathBuf) {
    if sources.is_empty() {
        return;
    }
    let n = sources.len();
    let dest_name = dest
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "/".into());
    let job = Arc::new(Job {
        cancel: AtomicBool::new(false),
        done: AtomicBool::new(false),
        bytes: AtomicU64::new(0),
        total: AtomicU64::new(0),
        label: format!(
            "{} {} item{} to “{dest_name}”",
            verb(op),
            n,
            if n == 1 { "" } else { "s" }
        ),
    });
    run_on_queue(job, move |job| {
        if op != DropOp::Link {
            job.total.store(total_size(&sources), Ordering::Relaxed);
        }
        run_job(op, &sources, &dest, job)
    });
}

/// Run `work` on the serial file-ops queue with progress/cancel, then record undo and report.
fn run_on_queue(
    job: Arc<Job>,
    work: impl FnOnce(&Job) -> (Vec<UndoRecord>, Vec<String>) + Send + 'static,
) {
    ACTIVE.with(|a| a.borrow_mut().push(job.clone()));
    RUNNING.fetch_add(1, Ordering::AcqRel);
    schedule_progress_panel(job.clone());
    QUEUE.with(|q| {
        q.exec_async(move || {
            let (records, errors) = work(&job);
            job.done.store(true, Ordering::Release);
            RUNNING.fetch_sub(1, Ordering::AcqRel);
            DispatchQueue::main().exec_async(move || {
                ACTIVE.with(|a| a.borrow_mut().retain(|j| !Arc::ptr_eq(j, &job)));
                finish(records, errors);
            });
        })
    });
}

/// ⌘D off the main thread (a big item on a non-APFS disk is a real copy).
pub fn duplicate(items: Vec<PathBuf>) {
    if items.is_empty() {
        return;
    }
    let n = items.len();
    let job = Arc::new(Job {
        cancel: AtomicBool::new(false),
        done: AtomicBool::new(false),
        bytes: AtomicU64::new(0),
        total: AtomicU64::new(0),
        label: format!("Duplicating {n} item{}", if n == 1 { "" } else { "s" }),
    });
    run_on_queue(job, move |job| {
        let mut records = Vec::new();
        let mut errors = Vec::new();
        for p in &items {
            if job.cancel.load(Ordering::Relaxed) {
                break;
            }
            match fs_core::duplicate(p) {
                Ok(created) => records.push(UndoRecord::Copied { created }),
                Err(e) => errors.push(format!(
                    "“{}”: {e}",
                    p.file_name().unwrap_or_default().to_string_lossy()
                )),
            }
        }
        (records, errors)
    });
}

/// The worker: one item at a time, asking about conflicts on the main thread.
fn run_job(
    op: DropOp,
    sources: &[PathBuf],
    dest: &Path,
    job: &Job,
) -> (Vec<UndoRecord>, Vec<String>) {
    let mut records = Vec::new();
    let mut errors = Vec::new();
    let mut remembered: Option<ConflictChoice> = None;
    let progress = |n: u64| {
        job.bytes.fetch_add(n, Ordering::Relaxed);
    };
    let ctl = CopyControl {
        cancel: Some(&job.cancel),
        progress: Some(&progress),
    };
    for src in sources {
        if job.cancel.load(Ordering::Relaxed) {
            break;
        }
        let mut on_conflict = |existing: &Path| -> ConflictChoice {
            if let Some(c) = remembered {
                return c;
            }
            let (choice, all) = ask_conflict(existing);
            match choice {
                None => {
                    job.cancel.store(true, Ordering::Relaxed); // "Stop"
                    ConflictChoice::Skip
                }
                Some(c) => {
                    if all {
                        remembered = Some(c);
                    }
                    c
                }
            }
        };
        let result = match op {
            DropOp::Copy => copy_item_ctl(src, dest, &mut on_conflict, &ctl)
                .map(|r| r.map(|to| UndoRecord::Copied { created: to })),
            DropOp::Move => move_item_ctl(src, dest, &mut on_conflict, &ctl).map(|r| {
                r.filter(|to| to != src).map(|to| UndoRecord::Moved {
                    from: src.clone(),
                    to,
                })
            }),
            DropOp::Link => link_item(src, dest, &mut on_conflict)
                .map(|r| r.map(|to| UndoRecord::Created { path: to })),
        };
        match result {
            Ok(Some(r)) => records.push(r),
            Ok(None) => {}
            Err(FsError::Cancelled) => break,
            Err(e) => errors.push(format!(
                "“{}”: {e}",
                src.file_name().unwrap_or_default().to_string_lossy()
            )),
        }
    }
    (records, errors)
}

/// Finder's conflict sheet. Returns (choice, apply-to-all); `None` means Stop.
/// Runs on the main thread; blocks the worker (not the UI) until answered.
fn ask_conflict(existing: &Path) -> (Option<ConflictChoice>, bool) {
    if let Ok(answer) = std::env::var("FERRITE_TEST_CONFLICT") {
        // Background checks answer automatically instead of showing a sheet.
        let c = match answer.as_str() {
            "replace" => Some(ConflictChoice::Replace),
            "skip" => Some(ConflictChoice::Skip),
            "stop" => None,
            _ => Some(ConflictChoice::KeepBoth),
        };
        return (c, true);
    }
    let name = existing
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let mut out = (None, false);
    let out_ptr = SendPtr(&mut out as *mut (Option<ConflictChoice>, bool));
    DispatchQueue::main().exec_sync(move || {
        let mtm = MainThreadMarker::new().expect("main");
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&ns(&format!(
            "An item named “{name}” already exists in this location."
        )));
        alert.setInformativeText(&ns(
            "Do you want to replace it with the one you're moving or copying?",
        ));
        alert.addButtonWithTitle(&ns("Keep Both"));
        alert.addButtonWithTitle(&ns("Stop"));
        alert.addButtonWithTitle(&ns("Replace"));
        alert.setShowsSuppressionButton(true);
        if let Some(b) = alert.suppressionButton() {
            b.setTitle(&ns("Apply to All"));
        }
        let resp = alert.runModal();
        let all = alert.suppressionButton().is_some_and(|b| b.state() == 1);
        let choice = if resp == NSAlertFirstButtonReturn {
            Some(ConflictChoice::KeepBoth)
        } else if resp == NSAlertSecondButtonReturn {
            None
        } else {
            Some(ConflictChoice::Replace) // the old item goes to the Trash, never deleted
        };
        // SAFETY: exec_sync keeps `out` alive and borrowed only here until it returns.
        unsafe { *out_ptr.get() = (choice, all) };
    });
    out
}

struct SendPtr<T>(*mut T);
// SAFETY: used only inside exec_sync, while the pointee is alive and not otherwise accessed.
unsafe impl<T> Send for SendPtr<T> {}
impl<T> SendPtr<T> {
    /// Taking `self` makes closures capture the whole wrapper (which is Send).
    fn get(self) -> *mut T {
        self.0
    }
}

fn finish(records: Vec<UndoRecord>, errors: Vec<String>) {
    if !records.is_empty() {
        UNDO.with(|u| u.borrow_mut().push(UndoRecord::Batch(records)));
    }
    if !errors.is_empty() && !background_mode() {
        super::util::show_error(
            "Some items couldn't be moved or copied.",
            &errors.join("\n"),
        );
    }
}

/// Record something done outside the queue (rename, new folder, trash…).
pub fn record(r: UndoRecord) {
    UNDO.with(|u| u.borrow_mut().push(r));
}

/// ⌘Z: undo the most recent file operation in any window. The record is taken on the main
/// thread; the disk work (which can be a full cross-volume copy) runs on the ops queue.
pub fn undo() {
    let Some(r) = UNDO.with(|u| u.borrow_mut().pop()) else {
        return;
    };
    QUEUE.with(|q| {
        q.exec_async(move || {
            if let Err(e) = fs_core::apply_undo(&r) {
                let msg = e.to_string();
                DispatchQueue::main().exec_async(move || {
                    if !background_mode() {
                        super::util::show_error("Couldn't undo", &msg);
                    }
                });
            }
        })
    });
}

pub fn can_undo() -> bool {
    UNDO.with(|u| !u.borrow().is_empty())
}

// ---------- progress panel ----------

pub struct PanelIvars {
    job: Arc<Job>,
    panel: RefCell<Option<Retained<NSPanel>>>,
    bar: RefCell<Option<Retained<NSProgressIndicator>>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "FerriteProgressController"]
    #[ivars = PanelIvars]
    pub struct ProgressController;

    unsafe impl NSObjectProtocol for ProgressController {}

    impl ProgressController {
        #[unsafe(method(cancelJob:))]
        fn cancel_job(&self, _s: Option<&AnyObject>) {
            self.ivars().job.cancel.store(true, Ordering::Relaxed);
        }
    }
);

/// Show a progress panel only if the job is still running after one second.
fn schedule_progress_panel(job: Arc<Job>) {
    if background_mode() {
        return; // never put windows in front of the user during background checks
    }
    let when = DispatchTime::NOW.time(1_000_000_000);
    DispatchQueue::main()
        .after(when, move || {
            if job.done.load(Ordering::Acquire) {
                return;
            }
            let mtm = MainThreadMarker::new().expect("main");
            let c = ProgressController::show(mtm, job);
            tick(c);
        })
        .ok();
}

impl ProgressController {
    fn show(mtm: MainThreadMarker, job: Arc<Job>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(PanelIvars {
            job: job.clone(),
            panel: RefCell::new(None),
            bar: RefCell::new(None),
        });
        // SAFETY: NSObject's init has this signature.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        // Closed when the job ends (released-when-closed is off below).
        let panel = {
            NSPanel::initWithContentRect_styleMask_backing_defer(
                NSPanel::alloc(mtm),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(420.0, 96.0)),
                NSWindowStyleMask::Titled,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: the controller keeps the panel alive.
        unsafe { panel.setReleasedWhenClosed(false) };
        panel.setTitle(&ns("Ferrite"));
        let content = panel.contentView().expect("content view");
        let label = NSTextField::labelWithString(&ns(&job.label), mtm);
        label.setFrame(NSRect::new(
            NSPoint::new(20.0, 60.0),
            NSSize::new(380.0, 20.0),
        ));
        let bar = NSProgressIndicator::new(mtm);
        bar.setStyle(NSProgressIndicatorStyle::Bar);
        bar.setMinValue(0.0);
        bar.setFrame(NSRect::new(
            NSPoint::new(20.0, 36.0),
            NSSize::new(300.0, 20.0),
        ));

        // SAFETY: target outlives the button (both owned by this controller).
        let cancel = unsafe {
            NSButton::buttonWithTitle_target_action(
                &ns("Cancel"),
                Some(&this),
                Some(sel!(cancelJob:)),
                mtm,
            )
        };
        cancel.setFrame(NSRect::new(
            NSPoint::new(330.0, 30.0),
            NSSize::new(80.0, 30.0),
        ));
        content.addSubview(&label);
        content.addSubview(&bar);
        content.addSubview(&cancel);
        panel.center();
        panel.makeKeyAndOrderFront(None);
        *this.ivars().panel.borrow_mut() = Some(panel);
        *this.ivars().bar.borrow_mut() = Some(bar);
        this
    }
}

/// Refresh the bar ten times a second until the job ends, then close the panel.
fn tick(c: Retained<ProgressController>) {
    let job = &c.ivars().job;
    if job.done.load(Ordering::Acquire) {
        if let Some(p) = c.ivars().panel.borrow_mut().take() {
            p.close();
        }
        return;
    }
    if let Some(bar) = c.ivars().bar.borrow().as_ref() {
        // The total arrives from the worker; until then (and for aliases) show a barber pole.
        let total = job.total.load(Ordering::Relaxed);
        bar.setIndeterminate(total == 0);
        if total > 0 {
            bar.setMaxValue(total as f64);
            bar.setDoubleValue(job.bytes.load(Ordering::Relaxed) as f64);
        }
    }
    let mtm = MainThreadMarker::new().expect("main");
    let bound = MainThreadBound::new(c, mtm);
    DispatchQueue::main()
        .after(DispatchTime::NOW.time(100_000_000), move || {
            let mtm = MainThreadMarker::new().expect("main");
            tick(bound.into_inner(mtm));
        })
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn total_size_counts_tree() {
        let t = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(t.path().join("d/e")).unwrap();
        std::fs::write(t.path().join("d/a"), vec![0u8; 10]).unwrap();
        std::fs::write(t.path().join("d/e/b"), vec![0u8; 5]).unwrap();
        std::fs::write(t.path().join("c"), vec![0u8; 3]).unwrap();
        assert_eq!(total_size(&[t.path().join("d"), t.path().join("c")]), 18);
    }
}
