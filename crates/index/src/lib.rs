//! Whole-disk metadata index: a memory-mapped columnar file in depth-first order, kept current
//! from FSEvents. No AppKit here.

mod format;

pub use format::{
    Columns, EntryId, Header, IndexBuilder, IndexData, MappedIndex, OpenError, Record, fold,
    lookup, open, path_of, stamp_to_time, stamp_to_unix, to_stamp, write,
};

mod scan;

pub use scan::{ScanError, ScanOptions, ScanProgress, ScanStats, scan};

mod overlay;
mod refresh;
mod watch;

pub use overlay::{Index, OvEntry};
pub use refresh::{RefreshKind, RefreshPolicy, RefreshStep, decide_refresh};
pub use watch::{
    SINCE_NOW, VolumeWatcher, WatchEvent, classify_event, current_event_id, dedupe_events,
    fsevents_db_uuid, is_excluded,
};
