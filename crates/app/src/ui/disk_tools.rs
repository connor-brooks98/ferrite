//! The disk tools' work, off the main thread: read the index (briefly, under its read lock),
//! then touch the disk only for the final list. Also where cleanup history lives, which Trash
//! is used, and Empty Trash.
//!
//! Test overrides (all optional, honoured only in test mode, i.e. `FERRITE_BACKGROUND=1`; a
//! normal run ignores them): `FERRITE_TOOLS_HOME`, `FERRITE_TOOLS_APPS`, `FERRITE_DOWNLOADS`,
//! `FERRITE_TOOLS_DIR` (history), `FERRITE_TRASH_DIR` (a folder used instead of the Trash;
//! test runs never empty anything else). Test runs without `FERRITE_TOOLS_DIR` keep their
//! history in a temp folder, never in the real Application Support folder.

use super::util::{background_mode, home, test_override};
use disktools::{
    Category, Checklist, CleanupHistory, DupOptions, DupProgress, Found, Group, Item,
    KindFilter, LargeOptions, Rules, TidyMove, TidyResult, Trasher, WalkOptions,
    default_excluded, default_keep, duplicate_candidates, find_duplicates, freeup_checklist,
    index_phase, reclaimable, size_candidates, unused_apps,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

fn env_path(k: &str) -> Option<PathBuf> {
    test_override(k)
}

pub fn tools_home() -> PathBuf {
    env_path("FERRITE_TOOLS_HOME").unwrap_or_else(home)
}

pub fn downloads_dir() -> PathBuf {
    env_path("FERRITE_DOWNLOADS").unwrap_or_else(|| tools_home().join("Downloads"))
}

fn apps_dir() -> PathBuf {
    env_path("FERRITE_TOOLS_APPS").unwrap_or_else(|| PathBuf::from("/Applications"))
}

fn data_dir() -> PathBuf {
    data_dir_for(env_path("FERRITE_TOOLS_DIR"), cfg!(test) || background_mode(), &home())
}

/// Where cleanup history lives: the override (test mode only), else a per-process temp folder
/// in test runs (they must never rewrite the real history), else Application Support.
fn data_dir_for(over: Option<PathBuf>, testing: bool, home: &Path) -> PathBuf {
    match over {
        Some(d) => d,
        None if testing => super::util::test_temp_dir("tools"),
        None => home.join("Library/Application Support/Ferrite"),
    }
}

pub fn history_file() -> PathBuf {
    data_dir().join("cleanup-history.json")
}

pub fn last_tidy_file() -> PathBuf {
    data_dir().join("last-tidy.json")
}

/// The system Trash, falling back to asking Finder for items macOS won't let us move ourselves
/// (seen with items in iCloud folders that the File Provider ignores, e.g. build folders).
struct SystemThenFinder;

impl Trasher for SystemThenFinder {
    fn trash(&self, p: &Path) -> Result<PathBuf, fs_core::FsError> {
        disktools::FallbackTrash {
            primary: &disktools::SystemTrash,
            fallback: &disktools::FinderTrash,
        }
        .trash(p)
    }
}

/// Where cleanups go: the real Trash (with the Finder fallback, except in background test runs,
/// where it would ask for permission on screen), or `FERRITE_TRASH_DIR` when set.
pub fn trasher() -> Box<dyn Trasher + Send> {
    match trash_target() {
        TrashTarget::Folder(d) => Box::new(disktools::FolderTrash(d)),
        TrashTarget::System => Box::new(disktools::SystemTrash),
        TrashTarget::SystemThenFinder => Box::new(SystemThenFinder),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum TrashTarget {
    /// Test mode's stand-in folder.
    Folder(PathBuf),
    System,
    SystemThenFinder,
}

fn trash_target() -> TrashTarget {
    match env_path("FERRITE_TRASH_DIR") {
        Some(d) => TrashTarget::Folder(d),
        None if background_mode() => TrashTarget::System,
        None => TrashTarget::SystemThenFinder,
    }
}

/// Test mode's stand-in Trash (`FERRITE_TRASH_DIR`), if any.
pub fn stand_in_trash() -> Option<PathBuf> {
    env_path("FERRITE_TRASH_DIR")
}

/// Move root-owned items to the Trash with an administrator password (the standard macOS
/// prompt). Returns what was moved.
pub fn trash_as_admin(paths: &[PathBuf]) -> Vec<disktools::Trashed> {
    let trash = home().join(".Trash");
    let quote = |p: &Path| format!("'{}'", p.to_string_lossy().replace('\'', "'\\''"));
    let mut moves = Vec::new();
    let mut taken: Vec<String> = Vec::new();
    for p in paths {
        let Some(name) = p.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        let mut dest_name = fs_core::unique_name(&trash, &name);
        let mut n = 2;
        while taken.contains(&dest_name) {
            dest_name = fs_core::unique_name(&trash, &format!("{name} {n}"));
            n += 1;
        }
        taken.push(dest_name.clone());
        moves.push((p.clone(), trash.join(dest_name)));
    }
    if moves.is_empty() {
        return Vec::new();
    }
    let script = moves
        .iter()
        .map(|(a, b)| format!("mv -n {} {}", quote(a), quote(b)))
        .collect::<Vec<_>>()
        .join("; ");
    let ok = std::process::Command::new("/usr/bin/osascript")
        .args([
            "-e",
            "on run argv",
            "-e",
            "do shell script (item 1 of argv) with administrator privileges",
            "-e",
            "end run",
            &script,
        ])
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        return Vec::new();
    }
    moves
        .into_iter()
        .filter(|(a, b)| !a.exists() && b.exists())
        .map(|(original, in_trash)| disktools::Trashed {
            original,
            in_trash,
            bytes: 0,
        })
        .collect()
}

/// The folders Empty Trash empties. Test (background) runs only ever empty `FERRITE_TRASH_DIR`;
/// a normal run ignores that variable and uses the real Trash folders.
pub fn trash_dirs() -> Result<Vec<PathBuf>, String> {
    if let Some(d) = env_path("FERRITE_TRASH_DIR") {
        return Ok(vec![d]);
    }
    // Unit tests and background runs never see (let alone empty) the real Trash.
    if cfg!(test) || background_mode() {
        return Err("Empty Trash is turned off in background test runs.".into());
    }
    // SAFETY: getuid has no preconditions.
    Ok(disktools::trash_dirs(&home(), unsafe { libc::getuid() }))
}

/// Whether any Trash folder holds something (for the sidebar's full/empty icon).
pub fn trash_has_items() -> bool {
    trash_dirs().is_ok_and(|dirs| {
        dirs.iter().any(|d| {
            std::fs::read_dir(d)
                .is_ok_and(|mut rd| rd.any(|e| e.is_ok_and(|e| e.file_name() != ".DS_Store")))
        })
    })
}

/// Everything in the Trash folders, read from disk (the index only tracks the Trash's size).
pub fn trash_entries() -> Result<Vec<fs_core::Entry>, String> {
    let dirs = trash_dirs()?;
    let mut out = Vec::new();
    for d in dirs {
        match fs_core::read_dir_bulk(&d) {
            Ok(list) => out.extend(list.into_iter().filter(|e| e.name != ".DS_Store")),
            // macOS guards ~/.Trash: without Full Disk Access it can't be listed, even though
            // moving items into it works. Say so rather than showing an empty Trash.
            Err(fs_core::FsError::PermissionDenied(_)) => return Err(TRASH_NEEDS_FDA.into()),
            Err(_) => {}
        }
    }
    Ok(out)
}

/// Shown in the Trash view when macOS won't let Ferrite list the Trash.
pub const TRASH_NEEDS_FDA: &str = "Ferrite needs Full Disk Access to show the Trash.\nTurn on Ferrite in System Settings → Privacy & Security → Full Disk Access.";

/// Put Trash items back where they came from. Returns (put back, items whose original place
/// isn't known, failures).
pub fn put_back(paths: &[PathBuf]) -> (Vec<PathBuf>, Vec<PathBuf>, Vec<(PathBuf, String)>) {
    let mut h = CleanupHistory::load(&history_file());
    let (mut done, mut unknown, mut failed) = (Vec::new(), Vec::new(), Vec::new());
    for p in paths {
        match disktools::put_back_target(p, &h) {
            None => unknown.push(p.clone()),
            Some(orig) => match disktools::put_back_item(p, &orig) {
                Ok(to) => {
                    h.forget(p);
                    done.push(to);
                }
                Err(e) => failed.push((p.clone(), e.to_string())),
            },
        }
    }
    if !done.is_empty() {
        let _ = h.save(&history_file());
    }
    (done, unknown, failed)
}

pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

pub fn bytes(n: u64) -> String {
    objc2_foundation::NSByteCountFormatter::stringFromByteCount_countStyle(
        n as i64,
        objc2_foundation::NSByteCountFormatterCountStyle::File,
    )
    .to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Mac,
    Home,
    Folder,
}

/// The filter row's settings.
#[derive(Debug, Clone)]
pub struct Filters {
    pub scope: Scope,
    pub kind: KindFilter,
    pub age_days: Option<u32>,
    pub min_bytes: u64,
}

/// How a running computation reports progress: counters the window polls, and partial results.
pub struct Progress {
    pub scanned: std::sync::Arc<std::sync::atomic::AtomicU64>,
    pub dupes: std::sync::Arc<DupProgress>,
    pub partial: Box<dyn Fn(Computed) + Send + Sync>,
}

/// Test hook: slow each progress tick down (to watch results stream in on small trees).
fn test_slow_tick() {
    if let Some(ms) = std::env::var("FERRITE_TOOLS_TEST_SLOW_TICK_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
    {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
}

/// What a tool computed: the list, duplicate sets (preferred copy first) for the last check
/// before trashing, a note for the status line, and Tidy's plan.
#[derive(Default)]
pub struct Computed {
    pub list: Checklist,
    pub sets: Vec<Vec<Item>>,
    pub note: String,
    pub plan: Vec<TidyMove>,
    /// Free Up Space's quick look, shown until the index is ready (then computed again).
    pub quick: bool,
}

fn item(f: &Found, bytes: u64, detail: String, checked: bool) -> Item {
    Item {
        path: f.path.clone(),
        name: f.name.clone(),
        kind: f.kind,
        flags: f.flags,
        bytes,
        size: f.size,
        mtime: f.mtime,
        detail,
        checked,
        dest: None,
    }
}

fn scope_path(f: &Filters, context: &Path) -> Option<PathBuf> {
    match f.scope {
        Scope::Mac => None,
        Scope::Home => Some(tools_home()),
        Scope::Folder => Some(context.to_path_buf()),
    }
}

/// The first index is still being built: nothing to read the full results from yet.
pub fn first_index_pending() -> bool {
    use super::index_service::{Status, status};
    matches!(status(), Status::Starting | Status::Indexing { .. })
}

/// An index (even one being refreshed or added to) already covers `p`.
fn has_index_for(p: &Path) -> bool {
    use index::Columns;
    super::index_service::with_indexes(|vols| vols.iter().any(|v| p.starts_with(v.base.root()))).unwrap_or(false)
}

/// Entries the quick look reads at most (about 5 s on a developer's Mac with 1.3M).
const QUICK_CAP: u64 = 3_000_000;

fn not_ready() -> Option<String> {
    use super::index_service::{Status, status};
    match status() {
        Status::Ready { .. } => None,
        _ => Some("The index isn't ready yet; results may be incomplete.".into()),
    }
}

/// `final_list`: also check which items need an administrator (a stat each, so not for the
/// partial lists shown while the walk runs).
fn large_list(found: &[Found], final_list: bool) -> Checklist {
    let items = found
        .iter()
        .map(|x| {
            let loc = super::results::location_text(&x.path);
            let detail = if final_list && disktools::needs_admin(&x.path) {
                format!("Needs an administrator password  ·  {loc}")
            } else {
                loc
            };
            item(x, x.alloc, detail, false)
        })
        .collect();
    Checklist {
        groups: vec![Group {
            items,
            ..Default::default()
        }],
    }
}

pub fn compute_large(f: &Filters, context: &Path, cancel: &AtomicBool, progress: &Progress) -> Computed {
    let home = tools_home();
    let o = LargeOptions {
        walk: WalkOptions {
            scope: scope_path(f, context),
            excluded: default_excluded(&home),
            include_hidden: true,
            ..Default::default()
        },
        min_bytes: f.min_bytes,
        kind: f.kind,
        older_than_days: f.age_days,
        now_unix: now_unix(),
        limit: 500,
    };
    let mut found: Vec<Found> = super::index_service::with_indexes(|vols| {
        let mut done: Vec<Found> = Vec::new();
        let mut base = 0u64;
        for v in vols {
            let mut last_scanned = 0;
            let top = disktools::large_files_streaming(
                v,
                &o,
                cancel,
                // Every tick when a test slows the walk down; otherwise a few times a second.
                if std::env::var_os("FERRITE_TOOLS_TEST_SLOW_TICK_MS").is_some() {
                    std::time::Duration::ZERO
                } else {
                    std::time::Duration::from_millis(150)
                },
                &mut |scanned, top| {
                    test_slow_tick();
                    last_scanned = scanned;
                    progress
                        .scanned
                        .store(base + scanned, std::sync::atomic::Ordering::Relaxed);
                    let mut so_far: Vec<Found> = done.iter().cloned().chain(top).collect();
                    so_far.sort_by_key(|f| std::cmp::Reverse(f.alloc));
                    so_far.truncate(o.limit);
                    (progress.partial)(Computed {
                        list: large_list(&so_far, false),
                        ..Default::default()
                    });
                },
            );
            base += last_scanned;
            done.extend(top);
        }
        done
    })
    .unwrap_or_default();
    found.sort_by_key(|f| std::cmp::Reverse(f.alloc));
    found.truncate(o.limit);
    // The index can lag the disk: show each item as it is now (gone ones drop out), so the
    // Trash's re-check matches what was shown.
    found.retain_mut(disktools::restat);
    found.sort_by_key(|f| std::cmp::Reverse(f.alloc));
    Computed {
        list: large_list(&found, true),
        note: not_ready().unwrap_or_default(),
        ..Default::default()
    }
}

/// Duplicate sets as checklist groups (nothing ticked: the owner picks which copies go; the
/// suggested keeper is labelled "Keep") plus the sets for the guard.
fn dup_groups(groups: &[disktools::DupGroup]) -> (Vec<Group>, Vec<Vec<Item>>) {
    let mut out = Vec::new();
    let mut sets = Vec::new();
    for g in groups {
        let keep = default_keep(g);
        let items: Vec<Item> = g
            .files
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let loc = super::results::location_text(&f.path);
                let detail = if i == keep { format!("Keep  ·  {loc}") } else { loc };
                item(f, reclaimable(f), detail, false)
            })
            .collect();
        let mut set = items.clone();
        set.swap(0, keep);
        sets.push(set);
        out.push(Group {
            title: format!("{} copies  ·  {} each", g.files.len(), bytes(g.size)),
            keep_one: true,
            items,
            ..Default::default()
        });
    }
    (out, sets)
}

fn dup_walk(scope: Option<PathBuf>, home: &Path) -> WalkOptions {
    let mut excluded = default_excluded(home);
    excluded.push(home.join("Library"));
    excluded.push(PathBuf::from("/Library"));
    WalkOptions {
        scope,
        excluded,
        include_hidden: false,
        ..Default::default()
    }
}

pub fn compute_dupes(f: &Filters, context: &Path, cancel: &AtomicBool, progress: &Progress) -> Computed {
    let home = tools_home();
    let o = DupOptions {
        walk: dup_walk(scope_path(f, context), &home),
        min_size: f.min_bytes,
    };
    let cands: Vec<Vec<Found>> = super::index_service::with_indexes(|vols| {
        vols.iter()
            .flat_map(|v| size_candidates(v, &o, cancel))
            .collect()
    })
    .unwrap_or_default();
    // The index lock is released: hashing never holds up live updates or searches.
    let mut groups = find_duplicates(cands, &progress.dupes, cancel);
    groups.truncate(2000);
    let (list, sets) = dup_groups(&groups);
    Computed {
        list: Checklist { groups: list },
        sets,
        note: not_ready().unwrap_or_default(),
        ..Default::default()
    }
}

pub fn compute_freeup(cancel: &AtomicBool, progress: &Progress) -> Computed {
    let home = tools_home();
    let rules = Rules {
        home: home.clone(),
        apps_dir: apps_dir(),
        downloads: downloads_dir(),
        now_unix: now_unix(),
    };
    if first_index_pending() && !has_index_for(&home) {
        let (list, capped) = disktools::quick_freeup(&home, rules.now_unix, cancel, &progress.scanned, QUICK_CAP);
        let mut note = "Partial — full scan in progress. Showing known developer and cache folders; \
                        the full list replaces this when the index is ready."
            .to_string();
        if capped {
            note.push_str(" Some sizes are lower bounds.");
        }
        return Computed {
            list,
            note,
            quick: true,
            ..Default::default()
        };
    }
    let dup_opts = DupOptions {
        walk: dup_walk(Some(home.clone()), &home),
        min_size: 1_000_000,
    };
    type Phase = (Vec<(Category, Vec<disktools::Candidate>)>, Vec<Found>, Vec<Vec<Found>>);
    let (mut cats, apps, cands): Phase = super::index_service::with_indexes(|vols| {
        let mut out: Phase = Default::default();
        for v in vols {
            let (c, a) = index_phase(v, &rules, cancel);
            out.0.extend(c);
            out.1.extend(a);
            out.2.extend(size_candidates(v, &dup_opts, cancel));
        }
        out
    })
    .unwrap_or_default();
    // Show what the index alone found while files are compared for duplicates.
    (progress.partial)(Computed {
        list: freeup_checklist(cats.clone(), |f| f.alloc),
        note: "Still comparing files for duplicates…".into(),
        ..Default::default()
    });
    let groups = find_duplicates(cands, &progress.dupes, cancel);
    cats.push((Category::Duplicates, duplicate_candidates(&groups, &home)));
    let now = rules.now_unix;
    cats.push((
        Category::UnusedApps,
        unused_apps(apps, now, &disktools::last_used, &disktools::bundle_id),
    ));
    for (_, v) in &mut cats {
        v.retain_mut(|c| disktools::restat(&mut c.found));
    }
    let list = freeup_checklist(cats, reclaimable);
    let listed: std::collections::HashSet<&Path> = list
        .groups
        .iter()
        .flat_map(|g| g.items.iter().map(|i| i.path.as_path()))
        .collect();
    // Guard every duplicate set that has a listed copy.
    let (_, sets) = dup_groups(&groups);
    let sets: Vec<Vec<Item>> = sets
        .into_iter()
        .filter(|s| s.iter().any(|i| listed.contains(i.path.as_path())))
        .collect();
    let note = [not_ready(), disktools::local_snapshot_note()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
    Computed {
        list,
        sets,
        note,
        ..Default::default()
    }
}

pub fn compute_tidy() -> Computed {
    let dir = downloads_dir();
    let plan = match disktools::plan_tidy(&dir, std::time::SystemTime::now()) {
        Ok(p) => p,
        Err(e) => {
            return Computed {
                note: format!("{} can't be read: {e}", dir.display()),
                ..Default::default()
            };
        }
    };
    let mut groups = Vec::new();
    for folder in disktools::TIDY_FOLDERS {
        let items: Vec<Item> = plan
            .iter()
            .filter(|m| m.folder == folder)
            .map(|m| Item {
                path: m.from.clone(),
                name: m
                    .from
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                kind: m.kind,
                flags: m.flags,
                bytes: m.size,
                size: m.size,
                mtime: m.mtime,
                detail: format!("→ {folder}"),
                checked: true,
                dest: Some(dir.join(folder)),
            })
            .collect();
        if !items.is_empty() {
            groups.push(Group {
                title: folder.to_string(),
                items,
                ..Default::default()
            });
        }
    }
    Computed {
        list: Checklist { groups },
        plan,
        ..Default::default()
    }
}

pub fn load_last_tidy() -> Option<TidyResult> {
    let s = std::fs::read_to_string(last_tidy_file()).ok()?;
    serde_json::from_str(&s).ok()
}

pub fn save_last_tidy(r: Option<&TidyResult>) {
    let p = last_tidy_file();
    match r {
        Some(r) => {
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            if let Ok(s) = serde_json::to_string(r) {
                let _ = std::fs::write(p, s);
            }
        }
        None => {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Finder's wording for the Empty Trash confirmation.
pub const EMPTY_TRASH_QUESTION: &str =
    "Are you sure you want to permanently erase the items in the Trash?";
pub const EMPTY_TRASH_WARNING: &str = "You can\u{2019}t undo this action.";

thread_local! {
    /// Background runs only: the test driver's answer to the next Empty Trash confirmation.
    static TEST_CONFIRM: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Test driver: answer the next Empty Trash confirmation (background runs only; the alert is
/// never shown there).
pub fn test_answer_confirmation(yes: bool) {
    TEST_CONFIRM.with(|c| c.set(Some(yes)));
}

/// Test driver: drop an answer nobody used (the button was disabled).
pub fn test_clear_confirmation() {
    TEST_CONFIRM.with(|c| c.set(None));
}

/// Empty Trash: count what's there, ask (unless `confirmed`, which only the test driver passes
/// and only test mode honours), delete permanently, and forget the emptied items' history.
/// `done` gets a message.
pub fn empty_trash_flow(confirmed: bool, done: impl FnOnce(String) + 'static) {
    // Skipping the question is for test runs on a stand-in Trash only.
    let confirmed = confirmed && background_mode() && stand_in_trash().is_some();
    let dirs = match trash_dirs() {
        Ok(d) => d,
        Err(e) => {
            done(e);
            return;
        }
    };
    let d2 = dirs.clone();
    super::content::in_background(
        move || {
            // Without Full Disk Access, macOS won't let apps read ~/.Trash.
            let denied = d2.iter().any(|d| {
                std::fs::read_dir(d).is_err_and(|e| {
                    matches!(e.raw_os_error(), Some(libc::EPERM) | Some(libc::EACCES))
                })
            });
            (disktools::trash_usage(&d2), denied)
        },
        move |((n, _size), denied)| {
            if denied && n == 0 {
                done("Ferrite can't open the Trash. Turn on Ferrite in System Settings › Privacy & Security › Full Disk Access.".into());
                return;
            }
            if n == 0 {
                done("The Trash is empty.".into());
                return;
            }
            if !confirmed {
                // Background runs never show the alert: the test driver answers it (or nobody
                // does, and nothing is deleted).
                let yes = if background_mode() {
                    match TEST_CONFIRM.with(|c| c.take()) {
                        Some(answer) => answer,
                        None => {
                            done("Empty Trash needs confirmation.".into());
                            return;
                        }
                    }
                } else {
                    let mtm = objc2_foundation::MainThreadMarker::new().expect("main");
                    let alert = objc2_app_kit::NSAlert::new(mtm);
                    alert.setAlertStyle(objc2_app_kit::NSAlertStyle::Critical);
                    alert.setMessageText(&super::util::ns(EMPTY_TRASH_QUESTION));
                    alert.setInformativeText(&super::util::ns(EMPTY_TRASH_WARNING));
                    alert.addButtonWithTitle(&super::util::ns("Empty Trash"));
                    alert.addButtonWithTitle(&super::util::ns("Cancel"));
                    alert.runModal() == objc2_app_kit::NSAlertFirstButtonReturn
                };
                if !yes {
                    done(String::new());
                    return;
                }
            }
            super::content::in_background(
                move || {
                    let out = disktools::empty_trash(&dirs);
                    let mut h = CleanupHistory::load(&history_file());
                    for d in &dirs {
                        h.forget_under(d);
                    }
                    let _ = h.save(&history_file());
                    out
                },
                move |out| {
                    let mut msg = format!("Emptied the Trash and freed {}.", bytes(out.freed));
                    if !out.failed.is_empty() {
                        msg.push_str(&format!(
                            " {} item{} couldn't be deleted.",
                            out.failed.len(),
                            if out.failed.len() == 1 { "" } else { "s" }
                        ));
                    }
                    done(msg);
                },
            );
        },
    );
}

#[cfg(test)]
mod override_tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn test_only_overrides_are_ignored_outside_test_mode() {
        let v = || Some(OsString::from("/tmp/somewhere"));
        assert_eq!(super::super::util::test_override_in("FERRITE_TRASH_DIR", v(), false), None);
        assert_eq!(
            super::super::util::test_override_in("FERRITE_TRASH_DIR", v(), true),
            Some(PathBuf::from("/tmp/somewhere"))
        );
        assert_eq!(super::super::util::test_override_in("FERRITE_TRASH_DIR", Some(OsString::new()), true), None);
    }

    /// The one test that sets these variables (the process is not in test mode: no
    /// FERRITE_BACKGROUND), so nothing it sets may take effect.
    #[test]
    fn stray_trash_and_tools_dirs_do_not_redirect_a_normal_run() {
        assert!(!background_mode(), "unit tests must not run with FERRITE_BACKGROUND=1");
        let tmp = tempfile::tempdir().unwrap();
        let decoy = tmp.path().join("decoy");
        std::fs::create_dir(&decoy).unwrap();
        std::fs::write(decoy.join("precious.txt"), "keep me").unwrap();
        // SAFETY: no other test in this binary reads or writes these variables.
        unsafe {
            std::env::set_var("FERRITE_TRASH_DIR", &decoy);
            std::env::set_var("FERRITE_TOOLS_DIR", &decoy);
        }
        assert_eq!(stand_in_trash(), None);
        assert_ne!(trash_target(), TrashTarget::Folder(decoy.clone()));
        assert!(!matches!(trash_dirs(), Ok(d) if d.contains(&decoy)));
        assert!(!history_file().starts_with(&decoy));
        unsafe {
            std::env::remove_var("FERRITE_TRASH_DIR");
            std::env::remove_var("FERRITE_TOOLS_DIR");
        }
        assert!(decoy.join("precious.txt").exists());
    }

    #[test]
    fn test_runs_never_keep_history_in_application_support() {
        let home = Path::new("/Users/someone");
        let real = home.join("Library/Application Support/Ferrite");
        assert_eq!(data_dir_for(None, false, home), real);
        let t = data_dir_for(None, true, home);
        assert!(!t.starts_with(&real) && t.starts_with(std::env::temp_dir()), "{t:?}");
        assert_eq!(data_dir_for(Some(PathBuf::from("/x")), true, home), PathBuf::from("/x"));
        // In unit tests themselves the history goes to a temp folder.
        assert!(!history_file().starts_with(&real));
    }
}
