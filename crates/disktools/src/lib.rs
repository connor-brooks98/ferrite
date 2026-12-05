//! Disk tools: Large Files, Free Up Space, Duplicates and Tidy Downloads. Everything reads the
//! whole-disk index; nothing here runs (or holds memory) until a tool window asks. No AppKit.

mod checklist;
mod dupes;
mod freeup;
mod large;
mod quick;
mod ring;
mod sizes;
mod tidy;
mod trash;
mod walk;

pub use checklist::{Checklist, Group, GroupState, Item};
pub use large::{KindFilter, LargeOptions, large_files, large_files_streaming};
pub use walk::{
    Found, Lite, WalkOptions, default_excluded, found_at, restat, walk_files, walk_files_ticking,
};
pub use sizes::{DiskSpace, disk_space, last_used, local_snapshot_note, private_size, reclaimable};
pub use trash::{
    CleanupHistory, EmptyOutcome, FallbackTrash, FinderTrash, FolderTrash, HISTORY_CAP, Outcome, PutBack, SystemTrash, Trashed,
    Trasher, empty_trash, finder_put_back_records, item_for_path, put_back_item, put_back_target, move_to_trash, needs_admin, summarize_skips, trash_dirs, trash_dirs_in,
    trash_usage, verify,
};
pub use dupes::{
    DupGroup, DupOptions, DupProgress, default_keep, find_duplicates, guard_copies, size_candidates,
};
pub use freeup::{
    Candidate, Category, Rules, bundle_id, duplicate_candidates, freeup_checklist, index_phase,
    normalize, unused_apps,
};
pub use tidy::{TIDY_FOLDERS, TidyMove, TidyResult, apply_tidy, folder_for, plan_tidy, undo_tidy};
pub use quick::quick_freeup;
pub use ring::{RingChild, RingSeg, ring_children, ring_hit, ring_layout};
