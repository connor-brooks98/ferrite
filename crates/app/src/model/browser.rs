use fs_core::SortKey;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ViewMode {
    Icon,
    #[default]
    List,
    Gallery,
}

/// What one browser window is showing, plus its back/forward history.
#[derive(Debug, Clone)]
pub struct BrowserState {
    pub location: PathBuf,
    pub view: ViewMode,
    pub show_hidden: bool,
    pub sort: (SortKey, bool),
    /// Icon view size in points (16–512).
    pub icon_size: u16,
    back_stack: Vec<PathBuf>,
    forward_stack: Vec<PathBuf>,
}

impl BrowserState {
    pub fn new(location: PathBuf) -> Self {
        Self {
            location,
            view: ViewMode::default(),
            show_hidden: false,
            sort: (SortKey::Name, true),
            icon_size: 64,
            back_stack: Vec::new(),
            forward_stack: Vec::new(),
        }
    }

    /// Go somewhere new: the current place joins the back history and forward is cleared.
    pub fn navigate(&mut self, to: PathBuf) {
        if to == self.location {
            return;
        }
        let from = std::mem::replace(&mut self.location, to);
        self.back_stack.push(from);
        self.forward_stack.clear();
    }

    /// Replace the location without touching history (e.g. the folder was deleted).
    pub fn relocate(&mut self, to: PathBuf) {
        self.location = to;
    }

    pub fn back(&mut self) -> Option<&Path> {
        let prev = self.back_stack.pop()?;
        let cur = std::mem::replace(&mut self.location, prev);
        self.forward_stack.push(cur);
        Some(&self.location)
    }

    pub fn forward(&mut self) -> Option<&Path> {
        let next = self.forward_stack.pop()?;
        let cur = std::mem::replace(&mut self.location, next);
        self.back_stack.push(cur);
        Some(&self.location)
    }

    pub fn can_back(&self) -> bool {
        !self.back_stack.is_empty()
    }
    pub fn can_forward(&self) -> bool {
        !self.forward_stack.is_empty()
    }
    pub fn enclosing(&self) -> Option<PathBuf> {
        self.location.parent().map(Path::to_path_buf)
    }
}

/// The closest folder at or above `p` that still exists. If the walk reaches `/Volumes`
/// (an unmounted disk) or `/`, fall back to `home`.
pub fn nearest_existing_ancestor(p: &Path, home: &Path) -> PathBuf {
    let mut cur = Some(p);
    while let Some(c) = cur {
        if c == Path::new("/Volumes") || c == Path::new("/") {
            break;
        }
        if c.is_dir() {
            return c.to_path_buf();
        }
        cur = c.parent();
    }
    home.to_path_buf()
}
