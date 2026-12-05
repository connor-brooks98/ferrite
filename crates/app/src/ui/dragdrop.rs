//! Shared drag-and-drop rules: read file URLs from a drag, and decide move / copy / alias the way
//! Finder does (same volume → move, other volume → copy, ⌥ copy, ⌘ move, ⌥⌘ alias).

use super::util::url_path;
use fs_core::{DropOp, Modifiers, plan_drop};
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{
    NSDragOperation, NSDraggingInfo, NSEvent, NSEventModifierFlags, NSPasteboard,
    NSPasteboardTypeFileURL,
};
use objc2_foundation::NSURL;
use std::path::{Path, PathBuf};

/// File paths on a pasteboard (drag or the general clipboard).
pub fn pasteboard_paths(pb: &NSPasteboard) -> Vec<PathBuf> {
    let Some(items) = pb.pasteboardItems() else {
        return Vec::new();
    };
    // SAFETY: NSPasteboardTypeFileURL is a valid pasteboard type constant.
    let ty = unsafe { NSPasteboardTypeFileURL };
    items
        .iter()
        .filter_map(|it| it.stringForType(ty))
        .filter_map(|s| NSURL::URLWithString(&s))
        .filter_map(|u| url_path(&u))
        .collect()
}

pub fn dragged_paths(info: &ProtocolObject<dyn NSDraggingInfo>) -> Vec<PathBuf> {
    pasteboard_paths(&info.draggingPasteboard())
}

/// The modifier keys held right now.
pub fn current_modifiers() -> Modifiers {
    let f = NSEvent::modifierFlags_class();
    Modifiers {
        option: f.contains(NSEventModifierFlags::Option),
        command: f.contains(NSEventModifierFlags::Command),
    }
}

/// What dropping `sources` into `dest` should do, or None if it can't (into itself, no-op move,
/// or nothing the drag source allows).
pub fn decide(
    sources: &[PathBuf],
    dest: &Path,
    mods: Modifiers,
    allowed: NSDragOperation,
) -> Option<DropOp> {
    let mut op = None;
    for s in sources {
        op = Some(plan_drop(s, dest, mods).ok()?); // IntoItself etc. → no drop at all
    }
    let mut op = op?;
    // Moving items into the folder they're already in does nothing.
    if op == DropOp::Move && sources.iter().all(|s| s.parent() == Some(dest)) {
        return None;
    }
    // Respect what the drag source permits (e.g. a read-only source only allows copy).
    let permits = |o: DropOp| allowed.contains(to_drag_op(o));
    if !permits(op) {
        op = [DropOp::Copy, DropOp::Move, DropOp::Link]
            .into_iter()
            .find(|o| permits(*o))?;
    }
    Some(op)
}

pub fn to_drag_op(op: DropOp) -> NSDragOperation {
    match op {
        DropOp::Move => NSDragOperation::Move,
        DropOp::Copy => NSDragOperation::Copy,
        DropOp::Link => NSDragOperation::Link,
    }
}
