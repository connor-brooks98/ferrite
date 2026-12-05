//! View settings in NSUserDefaults: `prefs.<folder path>` (JSON WindowPrefs) per folder,
//! `prefs.default` for folders without their own, and `prefs.hidden` for new windows.

use super::util::{defaults, ns};
use crate::model::WindowPrefs;
use std::path::Path;

fn get(key: &str) -> Option<WindowPrefs> {
    let s = defaults().stringForKey(&ns(key))?;
    serde_json::from_str(&s.to_string()).ok()
}

fn put(key: &str, p: &WindowPrefs) {
    if let Ok(json) = serde_json::to_string(p) {
        // SAFETY: an NSString is a valid property-list value.
        unsafe {
            defaults().setObject_forKey(Some(&ns(&json)), &ns(key))
        };
    }
}

pub fn load_for(folder: &Path) -> WindowPrefs {
    get(&format!("prefs.{}", folder.display()))
        .or_else(|| get("prefs.default"))
        .unwrap_or_default()
}

/// Save for this folder only. (Changing one folder's view must not change folders you haven't
/// visited — like Finder, whose default only changes via "Use as Defaults".)
pub fn save_for(folder: &Path, p: &WindowPrefs) {
    put(&format!("prefs.{}", folder.display()), p);
}

pub fn load_hidden() -> bool {
    defaults().boolForKey(&ns("prefs.hidden"))
}

pub fn save_hidden(on: bool) {
    defaults().setBool_forKey(on, &ns("prefs.hidden"));
}

/// Whether windows show the preview pane (default on; each window can toggle its own).
pub fn load_show_preview() -> bool {
    let d = defaults();
    d.objectForKey(&ns("showPreviewPane")).is_none() || d.boolForKey(&ns("showPreviewPane"))
}

pub fn save_show_preview(on: bool) {
    defaults().setBool_forKey(on, &ns("showPreviewPane"));
}

/// Whether double-clicking a supported file opens the Ferrite Viewer (default on).
pub fn load_double_click_viewer() -> bool {
    let d = defaults();
    d.objectForKey(&ns("doubleClickOpensViewer")).is_none() || d.boolForKey(&ns("doubleClickOpensViewer"))
}

pub fn save_double_click_viewer(on: bool) {
    defaults().setBool_forKey(on, &ns("doubleClickOpensViewer"));
}

/// Width of the preview pane in new windows (300 pt until the user drags it).
pub fn load_preview_width() -> f64 {
    let w = defaults().doubleForKey(&ns("previewPaneWidth"));
    if w >= 220.0 { w.min(520.0) } else { 300.0 }
}

pub fn save_preview_width(w: f64) {
    defaults().setDouble_forKey(w, &ns("previewPaneWidth"));
}
