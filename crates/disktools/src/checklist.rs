//! What a tool window shows: groups of items with checkboxes, and the rules for ticking them.

use fs_core::{EntryFlags, Kind};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub path: PathBuf,
    pub name: String,
    pub kind: Kind,
    pub flags: EntryFlags,
    /// Bytes this item frees (reclaimable) or, for Tidy, its size.
    pub bytes: u64,
    /// As scanned, for the check right before acting (files only).
    pub size: u64,
    pub mtime: u32,
    /// Why it's listed, where it is, or where it goes.
    pub detail: String,
    pub checked: bool,
    /// Tidy: the folder it moves into.
    pub dest: Option<PathBuf>,
}

impl Default for Item {
    fn default() -> Self {
        Item {
            path: PathBuf::new(),
            name: String::new(),
            kind: Kind::Other,
            flags: EntryFlags::empty(),
            bytes: 0,
            size: 0,
            mtime: 0,
            detail: String::new(),
            checked: false,
            dest: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Group {
    pub title: String,
    /// A line under the title (e.g. "Your call: unticked by default").
    pub note: String,
    /// Duplicates: at least one item must stay unticked (the copy that's kept).
    pub keep_one: bool,
    /// Sizes only: never ticked, never trashed from here (Free Up Space's big folders).
    pub view_only: bool,
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupState {
    Off,
    Mixed,
    On,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Checklist {
    pub groups: Vec<Group>,
}

impl Checklist {
    /// Flip one item. Returns false (and changes nothing) if that would tick every copy of a
    /// keep-one group.
    pub fn toggle(&mut self, g: usize, i: usize) -> bool {
        let Some(group) = self.groups.get_mut(g).filter(|g| !g.view_only) else {
            return false;
        };
        let Some(now) = group.items.get(i).map(|x| x.checked) else {
            return false;
        };
        if !now && group.keep_one && group.items.iter().filter(|x| !x.checked).count() <= 1 {
            return false;
        }
        group.items[i].checked = !now;
        true
    }

    /// Tick or untick a whole group. A keep-one group keeps one copy unticked: the one that's
    /// unticked already (or the first).
    pub fn set_group(&mut self, g: usize, on: bool) {
        let Some(group) = self.groups.get_mut(g).filter(|g| !g.view_only) else {
            return;
        };
        let keep = group.keep_one.then(|| {
            group
                .items
                .iter()
                .position(|x| !x.checked)
                .unwrap_or(0)
        });
        for (i, it) in group.items.iter_mut().enumerate() {
            it.checked = on && Some(i) != keep;
        }
    }

    pub fn set_all(&mut self, on: bool) {
        for g in 0..self.groups.len() {
            self.set_group(g, on);
        }
    }

    pub fn group_state(&self, g: usize) -> GroupState {
        let Some(group) = self.groups.get(g).filter(|g| !g.view_only) else {
            return GroupState::Off;
        };
        let n = group.items.iter().filter(|x| x.checked).count();
        let max = group.items.len() - usize::from(group.keep_one && !group.items.is_empty());
        if n == 0 {
            GroupState::Off
        } else if n >= max {
            GroupState::On
        } else {
            GroupState::Mixed
        }
    }

    pub fn checked(&self) -> Vec<&Item> {
        self.groups
            .iter()
            .filter(|g| !g.view_only)
            .flat_map(|g| g.items.iter())
            .filter(|i| i.checked)
            .collect()
    }

    pub fn checked_bytes(&self) -> u64 {
        self.checked().iter().map(|i| i.bytes).sum()
    }

    /// What can be acted on (view-only groups only show their sizes).
    pub fn total_bytes(&self) -> u64 {
        self.groups
            .iter()
            .filter(|g| !g.view_only)
            .flat_map(|g| g.items.iter())
            .map(|i| i.bytes)
            .sum()
    }

    pub fn group_bytes(&self, g: usize) -> u64 {
        self.groups
            .get(g)
            .map_or(0, |g| g.items.iter().map(|i| i.bytes).sum())
    }

    pub fn len(&self) -> usize {
        self.groups.iter().map(|g| g.items.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Is `p` listed in a view-only group (sizes only, never acted on)?
    pub fn is_view_only(&self, p: &std::path::Path) -> bool {
        self.groups
            .iter()
            .filter(|g| g.view_only)
            .any(|g| g.items.iter().any(|i| i.path == p))
    }

    /// Take the tick state of every item `old` also lists (ticked or unticked by the user);
    /// new items keep their default. Keep-one and view-only groups keep their own rules.
    pub fn carry_ticks(&mut self, old: &Checklist) {
        let was: std::collections::HashMap<&PathBuf, bool> = old
            .groups
            .iter()
            .filter(|g| !g.view_only)
            .flat_map(|g| g.items.iter().map(|i| (&i.path, i.checked)))
            .collect();
        for g in self.groups.iter_mut().filter(|g| !g.keep_one && !g.view_only) {
            for it in &mut g.items {
                if let Some(&c) = was.get(&it.path) {
                    it.checked = c;
                }
            }
        }
    }

    /// Drop items that were acted on. Empty groups go, and so do keep-one groups with a single
    /// copy left (nothing to choose any more).
    pub fn remove_paths(&mut self, paths: &[PathBuf]) {
        for g in &mut self.groups {
            g.items.retain(|i| !paths.contains(&i.path));
        }
        self.groups
            .retain(|g| !g.items.is_empty() && !(g.keep_one && g.items.len() < 2));
    }
}
