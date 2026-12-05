use super::ViewMode;
use fs_core::SortKey;
use serde::{Deserialize, Serialize};

pub const ICON_SIZE_MIN: u16 = 16;
pub const ICON_SIZE_MAX: u16 = 512;

/// Per-folder view settings, stored as JSON in NSUserDefaults (`prefs.<path>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowPrefs {
    pub view: ViewMode,
    pub show_hidden: bool,
    pub sort_key: SortKey,
    pub ascending: bool,
    pub icon_size: u16,
}

impl Default for WindowPrefs {
    fn default() -> Self {
        Self {
            view: ViewMode::List,
            show_hidden: false,
            sort_key: SortKey::Name,
            ascending: true,
            icon_size: 64,
        }
    }
}

impl WindowPrefs {
    pub fn set_icon_size(&mut self, s: u16) {
        self.icon_size = s.clamp(ICON_SIZE_MIN, ICON_SIZE_MAX);
    }
}
