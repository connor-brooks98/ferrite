//! Large Files: the biggest files and packages by bytes actually held on this disk.

use crate::walk::{Found, Lite, WalkOptions, walk_files_ticking};
use fs_core::Kind;
use index::{Columns, Index, stamp_to_unix};
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::atomic::AtomicBool;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KindFilter {
    #[default]
    Any,
    Videos,
    Images,
    Audio,
    Documents,
    Archives,
    Installers,
    Apps,
    Other,
}

impl KindFilter {
    pub const ALL: [KindFilter; 9] = [
        KindFilter::Any,
        KindFilter::Videos,
        KindFilter::Images,
        KindFilter::Audio,
        KindFilter::Documents,
        KindFilter::Archives,
        KindFilter::Installers,
        KindFilter::Apps,
        KindFilter::Other,
    ];

    pub fn label(self) -> &'static str {
        match self {
            KindFilter::Any => "Any Kind",
            KindFilter::Videos => "Videos",
            KindFilter::Images => "Images",
            KindFilter::Audio => "Music & Audio",
            KindFilter::Documents => "Documents",
            KindFilter::Archives => "Archives",
            KindFilter::Installers => "Installers",
            KindFilter::Apps => "Apps",
            KindFilter::Other => "Other",
        }
    }

    pub fn matches(self, k: Kind) -> bool {
        match self {
            KindFilter::Any => true,
            KindFilter::Videos => k == Kind::Video,
            KindFilter::Images => k == Kind::Image,
            KindFilter::Audio => k == Kind::Audio,
            KindFilter::Documents => {
                matches!(k, Kind::Pdf | Kind::Document | Kind::Text | Kind::Code)
            }
            KindFilter::Archives => k == Kind::Archive,
            KindFilter::Installers => k == Kind::Installer,
            KindFilter::Apps => k == Kind::Application,
            KindFilter::Other => matches!(k, Kind::Other | Kind::Package | Kind::Folder),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct LargeOptions {
    pub walk: WalkOptions,
    /// Minimum bytes held on disk.
    pub min_bytes: u64,
    pub kind: KindFilter,
    /// Only items not modified for this many days.
    pub older_than_days: Option<u32>,
    pub now_unix: i64,
    pub limit: usize,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Ranked(u64, usize);

/// The running top-k: a min-heap of (bytes, slot) and the slots (freed ones are None).
type TopK = (BinaryHeap<Reverse<Ranked>>, Vec<Option<Found>>);

/// The `limit` largest items (by allocated bytes), largest first. Cloud-only files hold no
/// local space, so they're never listed.
pub fn large_files<C: Columns>(idx: &Index<C>, o: &LargeOptions, cancel: &AtomicBool) -> Vec<Found> {
    large_files_streaming(idx, o, cancel, std::time::Duration::MAX, &mut |_, _| {})
}

/// `large_files`, also reporting `(entries scanned, current top items sorted)` at most every
/// `interval` while the walk runs, so a window can show results as they come in.
pub fn large_files_streaming<C: Columns>(
    idx: &Index<C>,
    o: &LargeOptions,
    cancel: &AtomicBool,
    interval: std::time::Duration,
    on_progress: &mut dyn FnMut(u64, Vec<Found>),
) -> Vec<Found> {
    let cutoff = o
        .older_than_days
        .map(|d| o.now_unix - d as i64 * 86_400);
    let pre = |l: &Lite| {
        l.alloc >= o.min_bytes.max(1)
            && !l.flags.is_dataless()
            && o.kind.matches(l.kind)
            && cutoff.is_none_or(|c| stamp_to_unix(l.mtime).is_some_and(|t| t < c))
    };
    let mut walk = o.walk.clone();
    walk.min_file_bytes = walk.min_file_bytes.max(o.min_bytes);
    let state: std::cell::RefCell<TopK> = Default::default();
    let sorted = |items: &[Option<Found>]| {
        let mut out: Vec<Found> = items.iter().flatten().cloned().collect();
        out.sort_by(|a, b| b.alloc.cmp(&a.alloc).then_with(|| a.path.cmp(&b.path)));
        out
    };
    let mut last = std::time::Instant::now();
    walk_files_ticking(
        idx,
        &walk,
        cancel,
        pre,
        |f| {
            if o.limit == 0 {
                return;
            }
            let mut st = state.borrow_mut();
            let (heap, items) = &mut *st;
            let r = Ranked(f.alloc, items.len());
            if heap.len() == o.limit {
                if heap.peek().is_some_and(|m| m.0 >= r) {
                    return;
                }
                if let Some(Reverse(out)) = heap.pop() {
                    items[out.1] = None; // free it
                }
            }
            heap.push(Reverse(r));
            items.push(Some(f));
        },
        &mut |scanned| {
            if last.elapsed() >= interval {
                last = std::time::Instant::now();
                on_progress(scanned, sorted(&state.borrow().1));
            }
        },
    );
    sorted(&state.into_inner().1)
}
