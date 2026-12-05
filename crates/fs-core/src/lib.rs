//! File-system rules for Ferrite. No AppKit in here: everything is plain, testable Rust.

mod archive;
mod bulk;
mod entry;
mod error;
mod info;
mod kind;
mod listing;
mod names;
mod ops;
mod tags;
mod trash;
mod undo;
mod xattr;

pub use archive::{compress, expand};
pub use info::{
    has_hidden_extension, mode_from_levels, read_comment, set_comment, set_hidden_extension,
    set_permissions,
};
pub use tags::{read_tags, write_tags};

pub use undo::{UNDO_CAP, UndoLog, UndoRecord, apply_undo};

pub use names::{duplicate_name, unique_name, untitled_folder_name, validate_name};
pub use ops::{
    ConflictChoice, CopyControl, DropOp, Modifiers, OnConflict, copy_item, copy_item_ctl,
    duplicate, link_item, move_item, move_item_ctl, new_folder, plan_drop, rename_item,
};
pub use trash::{trash_item, trash_item_detailed, use_stand_in_trash};

pub use bulk::read_dir_bulk;
pub use entry::{Entry, EntryFlags};
pub use error::FsError;
pub use kind::{Kind, kind_for};
pub use listing::{ListOptions, SortKey, finder_name_cmp, list_dir, sort_entries};
pub use tags::{Tag, TagColor};
