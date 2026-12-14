//! Background test driver. Inactive unless `FERRITE_TEST_SCRIPT` is set.
//!
//! Runs one command per step (every 300 ms) against the front window and appends JSON lines to
//! `FERRITE_TEST_OUT`. It never activates the app or sends keyboard/mouse events, so checks run
//! without disturbing whoever is using the Mac.
//!
//! Commands: `go <path>`, `search <text>`, `view icon|list|gallery`, `menu <selector:>`,
//! `select <name>[|<name>…]`, `sort <name|modified|size|kind|added|created> asc|desc`,
//! `newwindow`, `wait <ms>`, `dump <label>`, `quit`.
//! Preview pane: `preview <path>` (select it, wait for the pane, dump renderer/timings/facts),
//! `previewpane on|off`, `previewstate <label>`, `previewlayout`, `previewdownload`,
//! `previewbutton view|open`, `previewwidth <points>`, `selectseq <ms> <name>|<name>…` (one selection every <ms>).
//! Layout: `layout <label>` (toolbar bottom, split/pane/sidebar tops, pane width, divider grab
//! zones). Trash: `trashbar <label>`, `trashbarpress yes|no`. Every command that trashes or
//! empties (`trashbarpress`, `emptytrash`, `trashpath*`, `trashtreebg`, `ringtrash`) refuses to
//! run without the stand-in Trash (`FERRITE_TRASH_DIR`) and `FERRITE_TOOLS_DIR`.
//! `mark <label>` also records the app's memory footprint (`footprint_mb`).
//! Ferrite Viewer: `viewer <path>` (open it in the viewer with the front window's sort),
//! `viewerlink <label>` (dump the viewer process: pid, whether the last one is alive, spawns),
//! `viewerwaitclosed` (hold until Ferrite dropped the viewer and its process is gone, at most
//! 20 s). The viewer process runs its own script; see `viewer_link`.
//! Opening: `doubleclick` (the selection, as a double-click), `appmenu <selector:>` (send an
//! action with a nil target, e.g. the app-wide `toggleDoubleClickViewer:`), `routed <label>` (dump the files
//! sent to the viewer since the last `routed`/`previewstate` as `viewed`; `opened` lists the
//! default-app opens). `FERRITE_TEST_NO_VIEWER=1` records viewer opens without starting one.

use super::app_delegate::FerriteAppDelegate;
use super::util::home;
use crate::model::ViewMode;
use dispatch2::{DispatchQueue, DispatchTime, MainThreadBound};
use fs_core::SortKey;
use objc2::msg_send;
use objc2::runtime::Sel;
use objc2_foundation::MainThreadMarker;
use std::collections::VecDeque;
use std::io::Write;
use std::path::PathBuf;

thread_local! {
    /// The Get Info window the script is working with.
    static INFO: std::cell::RefCell<Option<objc2::rc::Retained<super::get_info::GetInfoController>>> =
        const { std::cell::RefCell::new(None) };
    /// Files the app would have opened in other apps (background mode never launches apps).
    static OPENED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub fn record_open(p: &std::path::Path) {
    OPENED.with(|o| o.borrow_mut().push(p.to_string_lossy().into_owned()));
}

thread_local! {
    /// Files the preview pane asked to show in the Ferrite Viewer.
    static VIEWED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    /// When the last `preview` command started waiting (it gives up after 10 s).
    static PREVIEW_T0: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
    static PREVIEW_PATH: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    /// When the last `viewerwaitclosed` started waiting.
    static VIEWER_T0: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
}

pub fn record_view(p: &std::path::Path) {
    VIEWED.with(|o| o.borrow_mut().push(p.to_string_lossy().into_owned()));
}

/// This process's physical footprint in MB (what `footprint` and Activity Monitor show).
pub(super) fn footprint_mb() -> f64 {
    let mut info: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
    // SAFETY: proc_pid_rusage fills a rusage_info_v2 for RUSAGE_INFO_V2.
    let r = unsafe {
        libc::proc_pid_rusage(
            libc::getpid(),
            libc::RUSAGE_INFO_V2,
            (&mut info as *mut libc::rusage_info_v2).cast(),
        )
    };
    if r == 0 {
        info.ri_phys_footprint as f64 / (1024.0 * 1024.0)
    } else {
        -1.0
    }
}

/// Kernel ledger figures for this task, in bytes: memory the live heap ([`live_mb`]) cannot see.
#[derive(Clone, Copy)]
pub(super) struct Ledger {
    /// Purgeable memory that is not volatile (the system may not drop it; it is in the
    /// footprint): CoreGraphics' decoded-image cache blocks while in use, IOSurfaces.
    pub purgeable_nonvolatile: u64,
    /// Purgeable memory marked volatile (the system may drop it; not in the footprint).
    pub purgeable_volatile: u64,
    /// Graphics-tagged memory in the footprint: IOAccelerator / Metal buffers and textures.
    pub graphics: u64,
}

/// Reads [`Ledger`] with `task_info(TASK_VM_INFO)`. `None` if the call fails or the kernel's
/// struct is too short to hold the ledger fields (callers then leave the fields out, so memory
/// checks fail instead of reading zeros).
pub(super) fn ledger() -> Option<Ledger> {
    // <mach/task_info.h> struct task_vm_info (4-byte packed), up to revision 3: a size, 2
    // ints, 16 sizes, phys_footprint, min/max address, then the int64 ledger fields.
    #[repr(C, packed(4))]
    struct VmInfo {
        virtual_size: u64,
        region_count: i32,
        page_size: i32,
        sizes: [u64; 16],
        phys_footprint: u64,
        min_max_address: [u64; 2],
        ledger_phys_footprint_peak: i64,
        ledger_purgeable_nonvolatile: i64,
        ledger_purgeable_nonvolatile_compressed: i64,
        ledger_purgeable_volatile: i64,
        ledger_purgeable_volatile_compressed: i64,
        ledger_tag_network: [i64; 4],
        ledger_tag_media: [i64; 4],
        ledger_tag_graphics_footprint: i64,
        ledger_tag_graphics_footprint_compressed: i64,
        ledger_tag_graphics_nofootprint: [i64; 2],
        ledger_tag_neural: [i64; 4],
    }
    const TASK_VM_INFO: u32 = 22;
    // SAFETY: zeroed is a valid VmInfo; task_info writes at most `count` 32-bit words into it.
    let info = unsafe {
        let mut info: VmInfo = std::mem::zeroed();
        let mut count = (std::mem::size_of::<VmInfo>() / 4) as u32;
        #[allow(deprecated)]
        let r = libc::task_info(
            libc::mach_task_self(),
            TASK_VM_INFO,
            (&mut info as *mut VmInfo).cast(),
            &mut count,
        );
        if r != 0 || (count as usize) < std::mem::size_of::<VmInfo>() / 4 {
            return None;
        }
        info
    };
    let sum = |a: i64, b: i64| (a.max(0) + b.max(0)) as u64;
    Some(Ledger {
        purgeable_nonvolatile: sum(
            info.ledger_purgeable_nonvolatile,
            info.ledger_purgeable_nonvolatile_compressed,
        ),
        purgeable_volatile: sum(
            info.ledger_purgeable_volatile,
            info.ledger_purgeable_volatile_compressed,
        ),
        graphics: sum(
            info.ledger_tag_graphics_footprint,
            info.ledger_tag_graphics_footprint_compressed,
        ),
    })
}

/// Live heap: bytes in use in the malloc zones, without the purgeable zone, plus the viewer
/// allocator's mapped blocks. Unlike the footprint, it does not count freed memory an allocator
/// keeps, so it shows retention (objects kept alive) without the allocator's noise. The
/// purgeable zone is left out: CoreGraphics keeps decoded-image cache entries there that are
/// marked volatile (the system may drop them, and they are not in the footprint); a PDF viewer
/// adds two 1.6 MB entries per file opened. Entries that are not volatile are counted by
/// [`ledger`] instead (`purgeable_nonvolatile`), which memory checks add to this figure.
/// Asking for the purgeable zone creates it if the process has none yet; an empty zone adds
/// nothing to either figure.
pub(super) fn live_mb() -> f64 {
    unsafe extern "C" {
        fn malloc_default_purgeable_zone() -> *mut libc::malloc_zone_t;
    }
    // SAFETY: zeroed is a valid malloc_statistics_t; a null zone means all zones, and the
    // purgeable zone pointer comes from malloc itself.
    let (all, purgeable) = unsafe {
        let mut all: libc::malloc_statistics_t = std::mem::zeroed();
        let mut purgeable: libc::malloc_statistics_t = std::mem::zeroed();
        libc::malloc_zone_statistics(std::ptr::null_mut(), &mut all);
        libc::malloc_zone_statistics(malloc_default_purgeable_zone(), &mut purgeable);
        (all.size_in_use, purgeable.size_in_use)
    };
    (all.saturating_sub(purgeable) + crate::big_alloc::mapped_bytes()) as f64 / (1024.0 * 1024.0)
}

fn front_pane(mtm: MainThreadMarker) -> Option<objc2::rc::Retained<super::BrowserWindowController>> {
    FerriteAppDelegate::shared(mtm).windows().last().cloned()
}

thread_local! {
    /// Benchmarks: when the last `newwindow` command started (Unix seconds).
    static NEWWIN_T0: std::cell::Cell<f64> = const { std::cell::Cell::new(0.0) };
}

pub(super) fn epoch_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

pub fn start_if_requested(delegate: &FerriteAppDelegate) {
    START.get_or_init(std::time::Instant::now);
    let Some(script) = std::env::var_os("FERRITE_TEST_SCRIPT") else {
        return;
    };
    // The driver runs only in test mode (FERRITE_BACKGROUND=1): the same gate as the test-only
    // path overrides, so a script can never act on the owner's real Trash or data.
    if !super::util::background_mode() {
        eprintln!("Ferrite: FERRITE_TEST_SCRIPT ignored without FERRITE_BACKGROUND=1");
        return;
    }
    super::util::hold_awake_for_tests();
    let text = std::fs::read_to_string(&script).unwrap_or_default();
    let cmds: VecDeque<String> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect();
    let _ = delegate;
    schedule(cmds, 600);
}

fn schedule(cmds: VecDeque<String>, ms: u64) {
    let mtm = MainThreadMarker::new().expect("main thread");
    let bound = MainThreadBound::new(cmds, mtm);
    let when = DispatchTime::NOW.time((ms * 1_000_000) as i64); // nanoseconds
    DispatchQueue::main()
        .after(when, move || {
            let mtm = MainThreadMarker::new().expect("main");
            let mut cmds = bound.into_inner(mtm);
            let next = match cmds.pop_front() {
                // Benchmarks: hold here until the whole-disk index is loaded (or built).
                Some(c)
                    if c == "waitready"
                        && !matches!(
                            super::index_service::status(),
                            super::index_service::Status::Ready { .. }
                        ) =>
                {
                    cmds.push_front(c);
                    250
                }
                Some(c) if c == "waitready" => 0,
                Some(c)
                    if c == "waitcaughtup" && super::index_service::caught_up_ms().is_none() =>
                {
                    cmds.push_front(c);
                    250
                }
                Some(c) if c == "waitcaughtup" => 0,
                // Disk tools: hold until every tool window finished computing or acting.
                Some(c) if c == "toolwait" && super::tool_window::any_busy() => {
                    cmds.push_front(c);
                    250
                }
                Some(c) if c == "toolwait" => 0,
                // Hold until the updater finished checking or installing.
                Some(c) if c == "updatewait" && super::updater::busy() => {
                    cmds.push_front(c);
                    250
                }
                Some(c) if c == "updatewait" => 0,
                // Hold until the front tool shows its first rows (or stops scanning).
                Some(c)
                    if c == "toolwaitrows"
                        && super::tool_window::front()
                            .is_some_and(|t| t.is_busy() && t.row_count() == 0) =>
                {
                    cmds.push_front(c);
                    50
                }
                Some(c) if c == "toolwaitrows" => 0,
                // Hold until the viewer process has gone (its last window closed).
                Some(c)
                    if c == "viewerwaitclosed"
                        && super::viewer_link::test_live()
                        && VIEWER_T0
                            .with(|t| {
                                let t0 = t.get().unwrap_or_else(std::time::Instant::now);
                                t.set(Some(t0));
                                t0
                            })
                            .elapsed()
                            .as_secs()
                            < 20 =>
                {
                    cmds.push_front(c);
                    50
                }
                Some(c) if c == "viewerwaitclosed" => {
                    VIEWER_T0.with(|t| t.set(None));
                    0
                }
                // preview <path>: select it, then hold until the pane has shown it.
                Some(c) if c.starts_with("preview ") => {
                    run(&c, mtm);
                    PREVIEW_T0.with(|t| t.set(Some(std::time::Instant::now())));
                    cmds.push_front("previewwait".into());
                    100
                }
                Some(c)
                    if c == "previewwait"
                        && PREVIEW_T0.with(|t| t.get()).is_some_and(|t| t.elapsed().as_secs() < 10)
                        && front_pane(mtm)
                            .is_some_and(|w| w.test_preview().is_some_and(|p| p.test_busy())) =>
                {
                    cmds.push_front(c);
                    10
                }
                Some(c) if c == "previewwait" => {
                    let w = front_pane(mtm);
                    let extra = w
                        .as_ref()
                        .and_then(|w| w.test_preview().map(|p| p.test_json()))
                        .unwrap_or_default();
                    let name = PREVIEW_PATH.with(|p| p.borrow().clone());
                    dump_extra(&format!("preview {name}"), &extra, &FerriteAppDelegate::shared(mtm));
                    300
                }
                Some(c) => run(&c, mtm),
                None => return,
            };
            schedule(cmds, next);
            if std::env::var_os("FERRITE_TEST_WAKE").is_some_and(|v| v == "1") {
                wake_event_loop(mtm);
            }
        })
        .ok();
}

/// With `FERRITE_TEST_WAKE=1` (scripts/pane_mem.sh), after each command: post an
/// application-defined event (internal to Ferrite: it activates nothing and reaches no
/// window). `-[NSApplication run]` keeps one autorelease pool open while it waits for the next
/// event, and everything the run loop does meanwhile (these commands, layout, display,
/// main-queue blocks) autoreleases into it; it is popped when an event arrives. A background
/// run gets no events, so without this its memory figures include every object autoreleased
/// since launch, which a user's next mouse move would free. Off by default so bench figures
/// stay comparable with earlier milestones' builds.
fn wake_event_loop(mtm: MainThreadMarker) {
    use objc2_app_kit::{NSApplication, NSEvent, NSEventModifierFlags, NSEventType};
    let ev = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
        NSEventType::ApplicationDefined,
        objc2_foundation::NSPoint::new(0.0, 0.0),
        NSEventModifierFlags::empty(),
        0.0,
        0,
        None,
        0,
        0,
        0,
    );
    if let Some(ev) = ev {
        NSApplication::sharedApplication(mtm).postEvent_atStart(&ev, false);
    }
}

/// Run one command; returns the delay before the next one.
/// Commands that trash or permanently delete run only on the stand-in Trash
/// (`FERRITE_TRASH_DIR`) with a throwaway history folder (`FERRITE_TOOLS_DIR`), never on the
/// real Trash or the real cleanup history. `None` means go ahead; otherwise why not.
fn destructive_refusal() -> Option<&'static str> {
    if !super::util::background_mode() {
        Some("not in test mode")
    } else if super::disk_tools::stand_in_trash().is_none() {
        Some("no FERRITE_TRASH_DIR stand-in")
    } else if super::util::test_override("FERRITE_TOOLS_DIR").is_none() {
        Some("no FERRITE_TOOLS_DIR")
    } else {
        None
    }
}

fn run(cmd: &str, mtm: MainThreadMarker) -> u64 {
    let (verb, arg) = cmd.split_once(' ').unwrap_or((cmd, ""));
    let delegate = FerriteAppDelegate::shared(mtm);
    let front = delegate.windows().last().cloned();
    if matches!(verb, "trashbarpress" | "ringtrash" | "trashpath" | "trashpathbg" | "trashtreebg" | "emptytrash")
        && let Some(why) = destructive_refusal()
    {
        dump(&format!("{verb} refused: {why}"), None, &delegate);
        return 300;
    }
    match (verb, front) {
        ("newwindow", _) => {
            NEWWIN_T0.with(|t| t.set(epoch_now()));
            let at = (!arg.is_empty()).then(|| expand(arg));
            delegate.new_window(at);
        }
        ("quit", _) => {
            objc2_app_kit::NSApplication::sharedApplication(mtm).terminate(None);
        }
        ("wait", _) => return arg.parse().unwrap_or(300),
        ("go", Some(w)) => w.navigate(expand(arg)),
        ("search", Some(w)) => w.test_set_search(arg),
        ("view", Some(w)) => w.set_view(match arg {
            "icon" => ViewMode::Icon,
            "gallery" => ViewMode::Gallery,
            _ => ViewMode::List,
        }),
        ("sort", Some(w)) => {
            let mut it = arg.split_whitespace();
            let key = match it.next().unwrap_or("name") {
                "modified" => SortKey::Modified,
                "size" => SortKey::Size,
                "kind" => SortKey::Kind,
                "added" => SortKey::Added,
                "created" => SortKey::Created,
                _ => SortKey::Name,
            };
            w.test_sort(key, it.next() != Some("desc"));
        }
        ("select", Some(w)) if arg.is_empty() => w.test_select(&[]),
        ("select", Some(w)) => {
            let loc = w.location();
            let paths: Vec<PathBuf> = arg.split('|').map(|n| if n.starts_with('/') { PathBuf::from(n) } else { loc.join(n) }).collect();
            w.test_select(&paths);
        }
        ("headerclick", Some(w)) => {
            let mut it = arg.split_whitespace();
            let col = it.next().unwrap_or("name").to_string();
            if let Some(l) = w.test_list() {
                l.test_header_click(&col, it.next() != Some("desc"));
            }
        }
        // drop <src>[|<src>…] [=> <dest folder>] [copy|move|link]  (default: plain drag)
        ("drop", Some(w)) => {
            let (spec, mode) = match arg.rsplit_once(' ') {
                Some((a, m)) if ["copy", "move", "link"].contains(&m) => (a, m),
                _ => (arg, ""),
            };
            let (srcs, dest) = match spec.split_once(" => ") {
                Some((a, d)) => (a, Some(expand(d))),
                None => (spec, None),
            };
            let paths: Vec<PathBuf> = srcs.split('|').map(expand).collect();
            let mods = match mode {
                "copy" => fs_core::Modifiers {
                    option: true,
                    command: false,
                },
                "move" => fs_core::Modifiers {
                    option: false,
                    command: true,
                },
                "link" => fs_core::Modifiers {
                    option: true,
                    command: true,
                },
                _ => fs_core::Modifiers::default(),
            };
            let op = w.test_drop(paths, dest, mods);
            dump(&format!("drop → {op}"), None, &delegate);
        }
        // trashdrop <path>[|<path>…]: drop on the sidebar's Trash row (hover / drop result).
        ("trashdrop", Some(w)) => {
            let paths: Vec<PathBuf> = arg.split('|').map(expand).collect();
            let r = w.test_trash_drop(paths);
            dump(&format!("trashdrop → {r}"), None, &delegate);
        }
        ("scrollinfo", Some(w)) => dump(&format!("scroll {}", w.test_scroll_offset()), None, &delegate),
        ("scrollto", Some(w)) => w.test_set_scroll_offset(arg.parse().unwrap_or(0.0)),
        ("pathmenu", Some(w)) => dump(&format!("pathmenu: {}", w.test_path_menu().join(" | ")), None, &delegate),
        ("copysel", Some(w)) => w.test_copy_selection(),
        ("searchmac", Some(w)) => w.test_search_mac(arg),
        ("scope", Some(w)) => w.test_set_scope(arg == "folder"),
        ("removechip", Some(w)) => w.test_remove_chip(arg.parse().unwrap_or(0)),
        ("openrow", Some(w)) => w.test_open_result(arg),
        ("sidebar", Some(w)) => w.test_sidebar(arg),
        // settings [updates]: open Settings (on the Updates tab). settingsset <what> <value>:
        // click a control (appearance auto|light|dark, doubleclick on|off, autocheck on|off,
        // checknow, install). settingsstate <label>: Settings as drawn.
        ("settings", _) => {
            if arg == "updates" {
                super::settings::show_updates(mtm);
            } else {
                super::settings::show(mtm);
            }
        }
        ("settingsset", _) => {
            let (what, value) = arg.split_once(' ').unwrap_or((arg, ""));
            super::settings::test_set(what, value);
        }
        // fakescan <entries> <estimate|none> <seconds ago>: show a first scan in progress.
        ("fakescan", _) => {
            let a: Vec<&str> = arg.split_whitespace().collect();
            let n = |i: usize| a.get(i).and_then(|x| x.parse::<u64>().ok());
            super::index_service::test_fake_scan(n(0).unwrap_or(0), n(1), n(2).unwrap_or(0));
        }
        ("endfakescan", _) => super::index_service::test_end_fake_scan(),
        // statusbar <label>: the front window's bottom bar text and progress bar.
        ("statusbar", Some(w)) => {
            let (text, progress) = w.test_status_bar();
            let extra = format!(
                "\"bar_text\":{},\"progress\":{}",
                json_str(&text),
                progress.map_or("null".to_string(), |p| format!("{p:.4}"))
            );
            dump_extra(&format!("statusbar {arg}"), &extra, &delegate);
        }
        ("settingsstate", _) => dump_extra(
            &format!("settings {arg}"),
            &super::settings::test_report(),
            &delegate,
        ),
        // sidebardrag <from section> <index> <to section> <gap>: drag a row between rows.
        // sidebaradd <section> <gap> <folder>: drop a folder between rows.
        // sidebarremove <section> <index>: Remove from Sidebar.
        ("sidebardrag" | "sidebaradd" | "sidebarremove", Some(w)) => {
            let a: Vec<&str> = arg.splitn(3, ' ').collect();
            let num = |i: usize| a.get(i).and_then(|x| x.parse::<usize>().ok());
            let ok = w.test_sidebar_controller().is_some_and(|sb| match verb {
                "sidebardrag" => {
                    let b: Vec<&str> = arg.split(' ').collect();
                    let n = |i: usize| b.get(i).and_then(|x| x.parse::<usize>().ok());
                    match (b.first(), n(1), b.get(2), n(3)) {
                        (Some(f), Some(i), Some(t), Some(g)) => sb.test_row_drop(f, i, t, g),
                        _ => false,
                    }
                }
                "sidebaradd" => match (a.first(), num(1), a.get(2)) {
                    (Some(t), Some(g), Some(p)) => sb.test_folder_drop(t, g, expand(p)),
                    _ => false,
                },
                _ => match (a.first(), num(1)) {
                    (Some(sec), Some(i)) => sb.test_remove(sec, i),
                    _ => false,
                },
            });
            dump(&format!("{verb} {arg} → {ok}"), None, &delegate);
        }
        // sidebarrows <label>: the Favorites and Locations rows, as drawn.
        ("sidebarrows", Some(w)) => {
            let (f, l, g) = w
                .test_sidebar_controller()
                .map(|sb| (sb.test_titles("favorites"), sb.test_titles("locations"), sb.test_sections()))
                .unwrap_or_default();
            let list = |v: &[String]| v.iter().map(|x| json_str(x)).collect::<Vec<_>>().join(",");
            let extra = format!(
                "\"favorites\":[{}],\"locations\":[{}],\"sections\":[{}]",
                list(&f),
                list(&l),
                list(&g)
            );
            dump_extra(&format!("rows {arg}"), &extra, &delegate);
        }
        ("savesearch", Some(w)) => w.test_save_search(),
        ("sizes", Some(w)) => {
            let label = format!("sizes {}", w.test_row_sizes());
            dump(&label, Some(&w), &delegate);
        }
        ("chips", Some(w)) => {
            let label = w.test_chips_label();
            dump(&label, Some(&w), &delegate);
        }
        ("mark", _) => dump_extra(
            arg,
            &format!(
                "\"footprint_mb\":{:.1},\"live_mb\":{:.1},\"epoch\":{:.4}",
                footprint_mb(),
                live_mb(),
                epoch_now()
            ),
            &delegate,
        ),
        ("preview", Some(w)) => {
            let p = expand(arg);
            PREVIEW_PATH.with(|n| {
                *n.borrow_mut() = p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            });
            if p.parent() != Some(w.location().as_path())
                && let Some(parent) = p.parent()
            {
                w.navigate(parent.to_path_buf());
            }
            w.test_select(&[p]);
        }
        ("previewpane", Some(w)) => w.test_preview_pane(arg != "off"),
        ("previewwidth", Some(w)) => w.test_set_pane_width(arg.parse().unwrap_or(300.0)),
        ("previewstate", Some(w)) => {
            let mut extra = w
                .test_preview()
                .map(|p| format!("{},\"width\":{:.1}", p.test_json(), p.test_width()))
                .unwrap_or_default();
            let viewed = VIEWED.with(|v| std::mem::take(&mut *v.borrow_mut()));
            extra.push_str(&format!(
                ",\"viewed\":[{}],\"footprint_mb\":{:.1},\"gallery_renderer\":{}",
                viewed.iter().map(|p| json_str(p)).collect::<Vec<_>>().join(","),
                footprint_mb(),
                json_str(&w.test_gallery_renderer())
            ));
            dump_extra(&format!("previewstate {arg}"), &extra, &delegate);
        }
        ("doubleclick", Some(w)) => w.test_double_click(),
        ("routed", _) => {
            let viewed = VIEWED.with(|v| std::mem::take(&mut *v.borrow_mut()));
            let extra = format!(
                "\"viewed\":[{}]",
                viewed.iter().map(|p| json_str(p)).collect::<Vec<_>>().join(",")
            );
            dump_extra(&format!("routed {arg}"), &extra, &delegate);
        }
        ("viewer", w) => {
            let sort = w.map(|w| w.test_sort_state()).unwrap_or((SortKey::Name, true));
            super::viewer_link::open_in_viewer(&expand(arg), sort.0, sort.1);
        }
        ("viewerlink", _) => {
            let (pid, last, spawns) = super::viewer_link::test_state();
            // SAFETY: kill with signal 0 only checks that the process exists.
            let alive = last.is_some_and(|p| unsafe { libc::kill(p as i32, 0) } == 0);
            let extra = format!(
                "\"viewer_pid\":{},\"last_viewer_pid\":{},\"last_viewer_alive\":{alive},\"viewer_spawns\":{spawns},\"last_viewer_end\":\"{}\",\"footprint_mb\":{:.1}",
                pid.map_or("null".into(), |p| p.to_string()),
                last.map_or("null".into(), |p| p.to_string()),
                super::viewer_link::test_last_end(),
                footprint_mb()
            );
            dump_extra(&format!("viewerlink {arg}"), &extra, &delegate);
        }
        // layout <label>: toolbar/split/pane/sidebar edges, pane width, divider grab zones.
        ("layout", Some(w)) => dump_extra(&format!("layout {arg}"), &w.test_layout_json(), &delegate),
        // trashbar <label>: the Empty Trash bar and the sidebar's Trash symbol.
        ("trashbar", Some(w)) => {
            let (shown, enabled, title) = w
                .test_trash_bar()
                .map(|b| (b.shown(), b.enabled(), b.title()))
                .unwrap_or_default();
            let extra = format!(
                "\"trashbar_shown\":{shown},\"trashbar_enabled\":{enabled},\"trashbar_title\":{},\"sidebar_trash_symbol\":{}",
                json_str(&title),
                json_str(super::sidebar::test_trash_symbol())
            );
            dump_extra(&format!("trashbar {arg}"), &extra, &delegate);
        }
        // trashbarpress yes|no: click Empty Trash and answer its confirmation (never shown in
        // background runs). Only ever empties FERRITE_TRASH_DIR (see disk_tools::trash_dirs).
        ("trashbarpress", Some(w)) => {
            if let Some(b) = w.test_trash_bar() {
                super::disk_tools::test_answer_confirmation(arg == "yes");
                if !b.press() {
                    // Disabled or hidden: nobody will use the answer.
                    super::disk_tools::test_clear_confirmation();
                }
            }
        }
        ("previewlayout", Some(w)) => {
            let extra = w.test_preview().map(|p| p.test_layout_json()).unwrap_or_default();
            dump_extra("previewlayout", &extra, &delegate);
        }
        ("previewdownload", Some(w)) => {
            if let Some(p) = w.test_preview() {
                p.test_press("download");
            }
        }
        ("previewbutton", Some(w)) => {
            if let Some(p) = w.test_preview() {
                p.test_press(arg);
            }
        }
        // selectseq <ms> <name>|<name>…: select each in turn, <ms> apart (rapid arrow keys).
        ("selectseq", Some(w)) => {
            let (ms, names) = arg.split_once(' ').unwrap_or(("20", arg));
            let ms: u64 = ms.parse().unwrap_or(20);
            let loc = w.location();
            let paths: Vec<PathBuf> = names.split('|').map(|n| loc.join(n)).collect();
            let n = paths.len() as u64;
            for (i, p) in paths.into_iter().enumerate() {
                let when = DispatchTime::NOW.time((i as u64 * ms * 1_000_000) as i64);
                let bound = MainThreadBound::new(w.clone(), mtm);
                DispatchQueue::main()
                    .after(when, move || {
                        let mtm = MainThreadMarker::new().expect("main");
                        bound.into_inner(mtm).test_select(&[p]);
                    })
                    .ok();
            }
            return n * ms + 50;
        }
        // tool freeup|large|dupes|tidy [folder]: open a disk tool (context = folder or front window)
        ("tool", w) => {
            let (which, folder) = arg.split_once(' ').unwrap_or((arg, ""));
            let kind = match which {
                "freeup" => crate::model::ToolKind::FreeUpSpace,
                "dupes" => crate::model::ToolKind::Duplicates,
                "tidy" => crate::model::ToolKind::TidyDownloads,
                _ => crate::model::ToolKind::LargeFiles,
            };
            let ctx = if folder.is_empty() {
                w.map(|w| w.location()).unwrap_or_else(home)
            } else {
                expand(folder)
            };
            super::tool_window::open(mtm, kind, ctx);
        }
        ("toolbusy", _) => {
            let label = super::tool_window::front()
                .map(|t| format!("toolbusy busy={} rows={}", t.is_busy(), t.row_count()))
                .unwrap_or_default();
            dump(&label, None, &delegate);
        }
        ("tooldump", _) => {
            let label = super::tool_window::front()
                .map(|t| t.test_dump())
                .unwrap_or_else(|| "tool none".into());
            dump(&label, None, &delegate);
        }
        ("toolselect", _) => {
            if let Some(t) = super::tool_window::front() {
                t.test_select(arg);
            }
        }
        // toolselectall: ⌘A in the list.
        ("toolselectall", _) => {
            if let Some(t) = super::tool_window::front() {
                t.test_select_all();
            }
        }
        ("toolcheck", _) => {
            if let Some(t) = super::tool_window::front() {
                t.test_check(arg);
            }
        }
        // toolclickcheck <name|group:i>: click that row's checkbox in the (scrolled) list.
        ("toolclickcheck", _) => {
            let ok = super::tool_window::front().is_some_and(|t| t.test_click_check(arg));
            if !ok {
                dump(&format!("toolclickcheck {arg}: no such row on screen"), None, &delegate);
            }
        }
        // toolexpand <group> on|off
        ("toolexpand", _) => {
            let (g, on) = arg.split_once(' ').unwrap_or((arg, "on"));
            if let (Some(t), Ok(g)) = (super::tool_window::front(), g.parse()) {
                t.test_expand(g, on == "on");
            }
        }
        ("toolscroll", _) => {
            if let Some(t) = super::tool_window::front() {
                t.test_scroll(arg.parse().unwrap_or(0.0));
            }
        }
        ("tooloutline", _) => {
            let label = super::tool_window::front()
                .map(|t| t.test_outline_state())
                .unwrap_or_default();
            dump(&label, None, &delegate);
        }
        ("putbackstatus", Some(w)) => {
            let label = w.test_last_put_back();
            dump(&label, Some(&w), &delegate);
        }
        ("toolset", _) => {
            let (k, v) = arg.split_once(' ').unwrap_or((arg, ""));
            if let Some(t) = super::tool_window::front() {
                t.test_set(k, v);
            }
        }
        // The main action as if its confirmation was accepted (background runs show no alerts).
        ("toolact", _) => {
            if let Some(t) = super::tool_window::front() {
                t.primary(true);
            }
        }
        ("toolundo", _) => {
            if let Some(t) = super::tool_window::front() {
                t.secondary();
            }
        }
        ("toolshot", _) => {
            let ok = super::tool_window::front().is_some_and(|t| t.test_snapshot(&expand(arg)));
            dump(&format!("toolshot {arg} {ok}"), None, &delegate);
        }
        // toolcellcheck <points>: narrow every column, report cells that overflow it.
        ("toolcellcheck", _) => {
            let r = super::tool_window::front()
                .map(|t| t.test_cell_check(arg.parse().unwrap_or(60.0)))
                .unwrap_or_else(|| "no tool".into());
            dump(&format!("cellcheck {r}"), None, &delegate);
        }
        // treemap on|off (List/Map) · ringdump · ringclick <name|Other|center> · ringup · ringtrash <name>
        ("treemap", _) | ("ringmap", _) => {
            if let Some(t) = super::tool_window::front() {
                t.set_map_mode(arg != "off");
            }
        }
        ("ringdump", _) => {
            let label = super::tool_window::front()
                .map(|t| t.test_ring_dump())
                .unwrap_or_else(|| "tool none".into());
            dump(&label, None, &delegate);
        }
        ("ringclick", _) => {
            if let Some(t) = super::tool_window::front() {
                t.test_ring_click(arg);
            }
        }
        ("ringup", _) => {
            if let Some(t) = super::tool_window::front() {
                t.ring_center_clicked();
            }
        }
        ("ringtrash", _) => {
            if let Some(t) = super::tool_window::front() {
                t.test_ring_trash(arg);
            }
        }
        // trashpath <path>: move ONE file the test created to the (stand-in) Trash through the
        // app's code path, and dump the full result.
        ("trashpath", _) => {
            let p = expand(arg);
            let label = match fs_core::trash_item_detailed(&p) {
                Ok(t) => format!("trashpath ok {}", t.display()),
                Err((e, d)) => format!("trashpath error {e} | {d}"),
            };
            dump(&label, None, &delegate);
        }
        // trashpathbg <path>: the same, on a background queue (as the disk tools do).
        ("trashpathbg", _) => {
            let p = expand(arg);
            super::content::in_background(
                move || match disktools::move_to_trash(
                    &[disktools::item_for_path(&p).unwrap_or_default()],
                    &*super::disk_tools::trasher(),
                ) {
                    o if !o.trashed.is_empty() => format!("trashpathbg ok {}", o.trashed[0].in_trash.display()),
                    o => format!("trashpathbg skipped {:?}", o.skipped),
                },
                |label| {
                    let mtm = MainThreadMarker::new().expect("main");
                    dump(&label, None, &FerriteAppDelegate::shared(mtm));
                },
            );
        }
        // trashtreebg <dir>: trash every file the test created under <dir> in one batch, the
        // way the disk tools do (one background queue, one item after another).
        ("trashtreebg", _) => {
            let dir = expand(arg);
            super::content::in_background(
                move || {
                    let mut items = Vec::new();
                    let mut stack = vec![dir];
                    while let Some(d) = stack.pop() {
                        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                            let p = e.path();
                            if p.is_dir() {
                                stack.push(p);
                            } else if let Some(it) = disktools::item_for_path(&p) {
                                items.push(it);
                            }
                        }
                    }
                    let t = std::time::Instant::now();
                    let o = disktools::move_to_trash(&items, &*super::disk_tools::trasher());
                    format!(
                        "trashtreebg {} trashed, {} skipped in {:.1} s; first skip: {:?}",
                        o.trashed.len(),
                        o.skipped.len(),
                        t.elapsed().as_secs_f64(),
                        o.skipped.first()
                    )
                },
                |label| {
                    let mtm = MainThreadMarker::new().expect("main");
                    dump(&label, None, &FerriteAppDelegate::shared(mtm));
                },
            );
        }
        ("toolclose", _) => {
            if let Some(t) = super::tool_window::front() {
                t.close();
            }
        }
        ("emptytrash", _) => {
            super::disk_tools::empty_trash_flow(arg == "confirm", |msg| {
                let mtm = MainThreadMarker::new().expect("main");
                let d = FerriteAppDelegate::shared(mtm);
                if let Some(w) = d.windows().last() {
                    w.trash_changed();
                }
                dump(&format!("emptytrash {msg}"), None, &d);
            });
        }
        ("overlayreport", _) => dump(
            &format!("overlay {}", super::index_service::overlay_report()),
            None,
            &delegate,
        ),
        ("quickpanel", _) => super::quick_panel::QuickPanel::test_type(mtm, arg),
        ("quickdump", _) => {
            let rows = super::quick_panel::QuickPanel::test_rows(mtm);
            dump(&format!("quickpanel {}", rows.join(" ; ")), None, &delegate);
        }
        // indexinject dropped|lost|rescanroot: simulate FSEvents trouble on every volume.
        ("indexinject", _) => {
            let ev = match arg {
                "lost" => index::WatchEvent::HistoryLost,
                "rescanroot" => index::WatchEvent::EventsDropped,
                _ => index::WatchEvent::EventsDropped,
            };
            super::index_service::test_inject(None, ev);
        }
        ("indexstatus", _) => dump(
            &format!(
                "index {:?} ready_ms {:.0} caught_up_ms {:.0} overlay {}",
                super::index_service::status(),
                super::index_service::ready_ms().unwrap_or(-1.0),
                super::index_service::caught_up_ms().unwrap_or(-1.0),
                super::index_service::overlay_len()
            ),
            None,
            &delegate,
        ),
        ("searchmac", _) => {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64;
            let q = query::parse(arg, now, 0, &home());
            let label = format!("searchmac {arg}");
            super::index_service::query(q, 50, move |r| {
                let names: Vec<String> = r
                    .rows
                    .iter()
                    .map(|e| e.path.to_string_lossy().into_owned())
                    .collect();
                let mtm = MainThreadMarker::new().expect("main");
                let d = FerriteAppDelegate::shared(mtm);
                dump(
                    &format!(
                        "{label} | total {} | {:.1} ms | {}",
                        r.total,
                        r.elapsed.as_secs_f64() * 1000.0,
                        names.join(" ; ")
                    ),
                    None,
                    &d,
                );
            });
        }
        ("validate", Some(w)) => {
            let sel = Sel::register(&std::ffi::CString::new(arg).unwrap());
            dump(
                &format!("validate {arg} = {}", w.test_validate(sel)),
                None,
                &delegate,
            );
        }
        ("selectall", Some(w)) => w.test_select_all(),
        ("reshow", Some(w)) => w.test_reshow(),
        ("sheet", Some(w)) => w.test_open_sheet(),
        ("tag", Some(w)) => w.test_tag(arg.parse().unwrap_or(0)),
        ("rename", Some(w)) => {
            if let Some((old, new)) = arg.split_once(" => ") {
                w.test_rename(&w.location().join(old), new);
            }
        }
        ("open", Some(w)) => {
            let p = w.location().join(arg);
            w.test_open(&[p]);
        }
        ("info", Some(w)) => {
            let p = w.location().join(arg);
            let c = super::get_info::show(mtm, &p);
            INFO.with(|i| *i.borrow_mut() = c);
        }
        ("infoset", _) => {
            let (field, value) = arg.split_once(' ').unwrap_or((arg, ""));
            INFO.with(|i| {
                if let Some(c) = i.borrow().as_ref() {
                    c.test_set(field, value);
                }
            });
        }
        ("infoclose", _) => {
            INFO.with(|i| {
                if let Some(c) = i.borrow_mut().take() {
                    c.test_close();
                }
            });
        }
        ("contextmenu", Some(w)) => {
            let titles = w.test_context_menu(arg != "background");
            dump(&format!("menu: {}", titles.join(" | ")), None, &delegate);
        }
        ("iconsize", Some(w)) => w.test_icon_size(arg.parse().unwrap_or(64.0)),
        ("expand", Some(w)) => {
            if let Some(l) = w.test_list() {
                l.test_expand(arg);
            }
        }
        ("menu", Some(w)) => {
            let sel = Sel::register(&std::ffi::CString::new(arg).unwrap());
            let app = objc2_app_kit::NSApplication::sharedApplication(mtm);
            // SAFETY: sendAction:to:from: with a nil sender; the target implements the action.
            let handled: bool = unsafe {
                msg_send![&*app, sendAction: sel, to: &*w, from: std::ptr::null::<objc2::runtime::AnyObject>()]
            };
            if !handled {
                dump(&format!("menu action not handled: {arg}"), None, &delegate);
            }
        }
        // appmenu <selector:>: send an action to the app (nil target), for app-wide items.
        ("appmenu", _) => {
            let sel = Sel::register(&std::ffi::CString::new(arg).unwrap());
            let app = objc2_app_kit::NSApplication::sharedApplication(mtm);
            // SAFETY: sendAction:to:from: with nil target and sender walks the responder chain.
            let handled: bool = unsafe {
                msg_send![&*app, sendAction: sel, to: std::ptr::null::<objc2::runtime::AnyObject>(), from: std::ptr::null::<objc2::runtime::AnyObject>()]
            };
            if !handled {
                dump(&format!("menu action not handled: {arg}"), None, &delegate);
            }
        }
        ("dump", w) => dump(arg, w.as_deref(), &delegate),
        _ => dump(&format!("unknown command: {cmd}"), None, &delegate),
    }
    300
}

fn expand(s: &str) -> PathBuf {
    match s.strip_prefix("~") {
        Some(rest) => home().join(rest.trim_start_matches('/')),
        None => PathBuf::from(s),
    }
}

pub(super) fn json_str(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// `dump` with extra JSON fields (`"key":value,…`, no braces) appended.
fn dump_extra(label: &str, extra: &str, d: &FerriteAppDelegate) {
    EXTRA.with(|e| *e.borrow_mut() = extra.to_string());
    dump(label, None, d);
}

thread_local! {
    static EXTRA: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

fn dump(label: &str, w: Option<&super::BrowserWindowController>, d: &FerriteAppDelegate) {
    let ms = START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis();
    let mut line = format!(
        "{{\"label\":{},\"ms\":{ms},\"windows\":{}",
        json_str(label),
        d.windows().len()
    );
    let opened = OPENED.with(|o| std::mem::take(&mut *o.borrow_mut()));
    if !opened.is_empty() {
        line.push_str(&format!(
            ",\"opened\":[{}]",
            opened
                .iter()
                .map(|p| json_str(p))
                .collect::<Vec<_>>()
                .join(",")
        ));
    }
    if let Some(w) = w {
        let st = w.test_state();
        line.push_str(&format!(
            ",\"title\":{},\"location\":{},\"view\":{},\"hidden\":{},\"overlay\":{},\"status\":{},\"count\":{},\"rows\":[{}],\"selection\":[{}]",
            json_str(&st.title),
            json_str(&st.location),
            json_str(&st.view),
            st.show_hidden,
            json_str(&st.overlay),
            json_str(&st.status),
            st.rows.len(),
            st.rows.iter().take(40).map(|r| json_str(r)).collect::<Vec<_>>().join(","),
            st.selection.iter().map(|r| json_str(r)).collect::<Vec<_>>().join(","),
        ));
    }
    if let Some(w) = w {
        let st = w.test_state();
        line.push_str(&format!(
            ",\"first_listing_epoch\":{:.4},\"filter_ms\":{:.3},\"newwin_t0\":{:.4}",
            st.first_listing_epoch,
            st.filter_ms,
            NEWWIN_T0.with(|t| t.get())
        ));
    }
    let extra = EXTRA.with(|e| std::mem::take(&mut *e.borrow_mut()));
    if !extra.is_empty() {
        line.push(',');
        line.push_str(&extra);
    }
    line.push('}');
    let out = std::env::var_os("FERRITE_TEST_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/dev/stderr"));
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(out)
    {
        // One write per line, so lines from Ferrite and its viewer never interleave.
        let _ = f.write_all(format!("{line}\n").as_bytes());
    }
}

/// A snapshot of one window for `dump`.
pub struct TestState {
    pub title: String,
    pub location: String,
    pub view: String,
    pub show_hidden: bool,
    pub overlay: String,
    pub status: String,
    pub first_listing_epoch: f64,
    pub filter_ms: f64,
    pub rows: Vec<String>,
    pub selection: Vec<String>,
}
