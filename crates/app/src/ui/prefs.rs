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

/// Light, Dark or Automatic (follow the system). Default: Automatic.
pub fn load_appearance() -> crate::model::Appearance {
    let s = defaults().stringForKey(&ns("appearance"));
    crate::model::Appearance::from_key(&s.map(|s| s.to_string()).unwrap_or_default())
}

pub fn save_appearance(a: crate::model::Appearance) {
    // SAFETY: an NSString is a valid property-list value.
    unsafe { defaults().setObject_forKey(Some(&ns(a.key())), &ns("appearance")) };
}

/// Make the app (every window, now and later) use the saved appearance.
pub fn apply_appearance(mtm: objc2_foundation::MainThreadMarker) {
    set_app_appearance(mtm, load_appearance());
}

/// Make the app use `which` (the viewer gets it from Ferrite, not from its own defaults copy).
pub fn set_app_appearance(mtm: objc2_foundation::MainThreadMarker, which: crate::model::Appearance) {
    use crate::model::Appearance;
    use objc2_app_kit::{NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua};
    let app = objc2_app_kit::NSApplication::sharedApplication(mtm);
    let named = |n| NSAppearance::appearanceNamed(n);
    // SAFETY: the appearance names are valid constants.
    let a = unsafe {
        match which {
            Appearance::Auto => None,
            Appearance::Light => named(NSAppearanceNameAqua),
            Appearance::Dark => named(NSAppearanceNameDarkAqua),
        }
    };
    app.setAppearance(a.as_deref());
}

/// Check GitHub for a newer Ferrite once a day (default on).
pub fn load_auto_update_check() -> bool {
    let d = defaults();
    d.objectForKey(&ns("autoUpdateCheck")).is_none() || d.boolForKey(&ns("autoUpdateCheck"))
}

pub fn save_auto_update_check(on: bool) {
    defaults().setBool_forKey(on, &ns("autoUpdateCheck"));
}

/// When the last update check finished (Unix seconds; 0: never).
pub fn load_last_update_check() -> i64 {
    defaults().integerForKey(&ns("lastUpdateCheck")) as i64
}

pub fn save_last_update_check(t: i64) {
    defaults().setInteger_forKey(t as isize, &ns("lastUpdateCheck"));
}

/// The newest version an automatic check has already shown (it isn't shown again).
pub fn load_update_shown() -> String {
    defaults()
        .stringForKey(&ns("updateShownVersion"))
        .map(|s| s.to_string())
        .unwrap_or_default()
}

pub fn save_update_shown(v: &str) {
    // SAFETY: an NSString is a valid property-list value.
    unsafe { defaults().setObject_forKey(Some(&ns(v)), &ns("updateShownVersion")) };
}

fn load_strings(key: &str) -> Vec<String> {
    defaults()
        .stringArrayForKey(&ns(key))
        .map(|a| a.iter().map(|s| s.to_string()).collect())
        .unwrap_or_default()
}

fn save_strings(key: &str, items: &[String]) {
    let strs: Vec<_> = items.iter().map(|s| ns(s)).collect();
    let arr = objc2_foundation::NSArray::from_retained_slice(&strs);
    // SAFETY: an NSArray of NSStrings is a valid property-list value.
    unsafe { defaults().setObject_forKey(Some(&arr), &ns(key)) };
}

fn load_string(key: &str) -> String {
    defaults().stringForKey(&ns(key)).map(|s| s.to_string()).unwrap_or_default()
}

fn save_string(key: &str, v: &str) {
    // SAFETY: an NSString is a valid property-list value.
    unsafe { defaults().setObject_forKey(Some(&ns(v)), &ns(key)) };
}

/// Where new windows open (default Home).
pub fn load_new_window_at() -> crate::model::NewWindowAt {
    crate::model::NewWindowAt::from_key(&load_string("newWindowFolder"))
}

pub fn save_new_window_at(w: crate::model::NewWindowAt) {
    save_string("newWindowFolder", w.key());
}

/// The folder a window last went to (for "The last folder you were in").
pub fn load_last_folder() -> Option<std::path::PathBuf> {
    let s = load_string("lastFolder");
    (!s.is_empty()).then(|| s.into())
}

pub fn save_last_folder(p: &Path) {
    save_string("lastFolder", &p.to_string_lossy());
}

/// The view folders open in until you change it there (`prefs.default`).
pub fn load_default_view() -> crate::model::ViewMode {
    get("prefs.default").unwrap_or_default().view
}

pub fn save_default_view(v: crate::model::ViewMode) {
    let mut p = get("prefs.default").unwrap_or_default();
    p.view = v;
    put("prefs.default", &p);
}

/// The quick-search shortcut (default ⌥Space).
pub fn load_hotkey() -> crate::model::Hotkey {
    crate::model::Hotkey::from_key(&load_string("quickSearchShortcut"))
}

pub fn save_hotkey(h: crate::model::Hotkey) {
    save_string("quickSearchShortcut", h.key);
}

/// Which optional sidebar items show (saved as the hidden ones).
pub fn load_sidebar_show() -> crate::model::SidebarShow {
    crate::model::SidebarShow::from_hidden(&load_strings("sidebarHidden"))
}

pub fn save_sidebar_show(s: crate::model::SidebarShow) {
    let hidden: Vec<String> = s.hidden_keys().into_iter().map(String::from).collect();
    save_strings("sidebarHidden", &hidden);
}

/// Folders left out of search results.
pub fn load_search_exclusions() -> Vec<std::path::PathBuf> {
    load_strings("searchExclusions").into_iter().map(Into::into).collect()
}

pub fn save_search_exclusions(list: &[std::path::PathBuf]) {
    let v: Vec<String> = list.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    save_strings("searchExclusions", &v);
}
