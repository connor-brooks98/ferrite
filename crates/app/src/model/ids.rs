use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Row ids that stay the same for the same path across reloads, so NSOutlineView keeps folders
/// expanded and the selection in place when a folder refreshes — while different paths never
/// share an id (which would expand an unrelated row).
#[derive(Default)]
pub struct IdMap {
    ids: HashMap<PathBuf, u64>,
    next: u64,
}

impl IdMap {
    pub fn id_for(&mut self, p: &Path) -> u64 {
        if let Some(id) = self.ids.get(p) {
            return *id;
        }
        self.next += 1;
        self.ids.insert(p.to_path_buf(), self.next);
        self.next
    }
}
