//! The Large Files map: one ring for the current folder, one arc per child sized by bytes on
//! disk, largest first clockwise from 12 o'clock. Pure math here (layout and hit-testing), plus
//! reading a folder's children from the index.

use fs_core::{EntryFlags, Kind};
use index::{Columns, Index};
use std::path::{Path, PathBuf};

/// One arc of the ring. Angles are degrees clockwise from 12 o'clock; `start..end`.
#[derive(Debug, Clone, PartialEq)]
pub struct RingSeg {
    /// Which child (index into the sizes given), or None for the merged "Other" segment.
    pub child: Option<usize>,
    pub start: f64,
    pub end: f64,
    pub bytes: u64,
    /// How many children this segment stands for (1, or the size of "Other").
    pub count: usize,
    /// For "Other": the children merged into it, largest first.
    pub members: Vec<usize>,
}

/// Lay the ring out. Children under `other_share` of the total merge into one "Other" segment
/// (when there are at least two of them); zero sizes are left out; `gap` degrees separate
/// segments (none when there's only one).
pub fn ring_layout(sizes: &[u64], gap: f64, other_share: f64) -> Vec<RingSeg> {
    let total: u64 = sizes.iter().sum();
    if total == 0 {
        return Vec::new();
    }
    let mut order: Vec<usize> = (0..sizes.len()).filter(|&i| sizes[i] > 0).collect();
    order.sort_by(|&a, &b| sizes[b].cmp(&sizes[a]).then(a.cmp(&b)));
    let small: Vec<usize> = order
        .iter()
        .copied()
        .filter(|&i| (sizes[i] as f64) < total as f64 * other_share)
        .collect();
    let mut parts: Vec<(Option<usize>, u64, Vec<usize>)> = Vec::new();
    if small.len() >= 2 {
        for &i in order.iter().filter(|i| !small.contains(i)) {
            parts.push((Some(i), sizes[i], Vec::new()));
        }
        parts.push((None, small.iter().map(|&i| sizes[i]).sum(), small));
    } else {
        parts.extend(order.iter().map(|&i| (Some(i), sizes[i], Vec::new())));
    }
    let gaps = if parts.len() > 1 { gap * parts.len() as f64 } else { 0.0 };
    let usable = (360.0 - gaps).max(0.0);
    let mut out = Vec::with_capacity(parts.len());
    let mut at = 0.0;
    for (child, bytes, members) in parts {
        let span = usable * bytes as f64 / total as f64;
        out.push(RingSeg {
            child,
            start: at,
            end: at + span,
            bytes,
            count: if child.is_some() { 1 } else { members.len() },
            members,
        });
        at += span + if gaps > 0.0 { gap } else { 0.0 };
    }
    out
}

/// Which segment is at offset (dx, dy) from the center (dy grows downward), between the
/// `inner` and `outer` radius. None in the hole, outside, or in a gap.
pub fn ring_hit(segs: &[RingSeg], inner: f64, outer: f64, dx: f64, dy: f64) -> Option<usize> {
    let r = (dx * dx + dy * dy).sqrt();
    if r < inner || r > outer {
        return None;
    }
    let deg = (dx.atan2(-dy).to_degrees() + 360.0) % 360.0;
    segs.iter().position(|s| deg >= s.start && deg < s.end)
}

/// One child of the folder shown.
#[derive(Debug, Clone, PartialEq)]
pub struct RingChild {
    pub path: PathBuf,
    pub name: String,
    pub kind: Kind,
    pub flags: EntryFlags,
    /// Bytes on disk (folders: everything inside).
    pub bytes: u64,
    pub size: u64,
    pub mtime: u32,
    /// A folder you can click into (packages count as single items).
    pub folder: bool,
}

/// The folder's children with their sizes (largest first), and how many items it holds in all.
pub fn ring_children<C: Columns>(idx: &Index<C>, dir: &Path) -> (Vec<RingChild>, u64) {
    let mut kids: Vec<RingChild> = idx
        .children(dir)
        .into_iter()
        .filter(|e| !e.flags.contains(EntryFlags::SYMLINK))
        .map(|e| {
            let bytes = if e.flags.is_dir() {
                idx.rollup(&e.path).map_or(0, |r| r.1)
            } else {
                e.alloc
            };
            RingChild {
                folder: e.flags.is_dir() && !e.flags.is_package(),
                path: e.path,
                name: e.name,
                kind: e.kind,
                flags: e.flags,
                bytes,
                size: e.size,
                mtime: e.mtime,
            }
        })
        .collect();
    kids.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
    let items = index::lookup(&idx.base, dir).map_or(kids.len() as u64, |id| {
        idx.base.subtree(id).len().saturating_sub(1) as u64
    });
    (kids, items)
}
