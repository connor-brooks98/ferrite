//! Pure UI state. No AppKit here, so all of it is unit-tested.

mod browser;
mod ids;
mod lru;
mod pane;
mod prefs;
mod settings;
mod sidebar;
mod update;

pub use browser::{BrowserState, ViewMode, nearest_existing_ancestor};
pub use ids::IdMap;
pub use lru::LruCache;
pub use pane::{PaneMotion, divider_grab_rect, pane_wanted};
pub use prefs::{ICON_SIZE_MAX, ICON_SIZE_MIN, WindowPrefs};
pub use sidebar::{
    AIRDROP_ENTRY, RECENTS_ENTRY, SavedSearch, SidebarDrop, SidebarItem, SidebarModel,
    SidebarSection, ToolKind, cloud_drives, cloud_titles, saved_searches_from_json,
    saved_searches_to_json,
};
pub use settings::{Hotkey, NewWindowAt, SidebarShow, group as settings_group, scan_progress};
pub use update::{Appearance, InstallWay, Release, Version, check_due, install_way, parse_release};
