//! Owns the whole-disk indexes. One background thread opens each volume's index file (or runs the
//! `ferrite-indexer` helper process to create it), replays FSEvents from the file's saved event
//! id, and applies live changes. Queries run on other background threads under a read lock.

use super::content::in_background;
use super::util::{background_mode, home};
use index::{Columns, Index, MappedIndex, VolumeWatcher, WatchEvent, open};
use query::{Query, Results};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Starting,
    Indexing {
        entries: u64,
        /// About how many items the disk holds (None: unknown).
        estimate: Option<u64>,
    },
    Ready {
        entries: u64,
    },
    /// A fresh index is being built in the background; the current one keeps answering.
    Refreshing {
        entries: u64,
    },
    /// A volume couldn't be indexed (retried every 10 minutes); searches miss it meanwhile.
    Unavailable(String),
}

struct Volume {
    root: PathBuf,
    idx: Index<MappedIndex>,
    // Mutex-wrapped so the shared volume list is Sync (only the service thread touches them).
    events: Mutex<Receiver<WatchEvent>>,
    _watcher: Mutex<Option<VolumeWatcher>>,
    /// FSEvents has delivered everything since the file's saved event id.
    caught_up: bool,
    /// When FSEvents last delivered anything (Unix seconds), for the refresh debounce.
    last_event: u64,
    /// Feeds the same queue as the watcher (test hook: simulated FSEvents).
    test_tx: Mutex<Sender<WatchEvent>>,
}

static CAUGHT_UP_AFTER: Mutex<Option<Duration>> = Mutex::new(None);

/// When every volume had replayed the changes made while Ferrite wasn't running, in ms after
/// launch (None until then).
pub fn caught_up_ms() -> Option<f64> {
    let all = svc()?.vols.read().ok()?.iter().all(|v| v.caught_up);
    all.then(|| *CAUGHT_UP_AFTER.lock().unwrap())
        .flatten()
        .map(|d| d.as_secs_f64() * 1000.0)
}

/// True while the index is still loading or replaying the changes made while Ferrite wasn't
/// running (scans then wait behind it, so the tools note why they're slow).
pub fn catching_up() -> bool {
    if matches!(status(), Status::Starting | Status::Indexing { .. }) {
        return true;
    }
    svc().and_then(|s| s.vols.read().ok().map(|v| v.iter().any(|v| !v.caught_up))).unwrap_or(false)
}

/// Apply one volume's queued changes, a folder at a time, so the lock is only ever held
/// briefly (searches and the main thread never wait behind a long replay).
fn apply_pending(root: &Path) {
    let evs: Vec<WatchEvent> = {
        let vols = svc().unwrap().vols.read().unwrap();
        match vols.iter().find(|v| v.root == root) {
            Some(v) => v.events.lock().unwrap().try_iter().collect(),
            None => return,
        }
    };
    let mut finished_catch_up = false;
    if !evs.is_empty()
        && let Ok(mut vols) = svc().unwrap().vols.write()
        && let Some(v) = vols.iter_mut().find(|v| v.root == root)
    {
        v.last_event = unix_now();
    }
    for ev in index::dedupe_events(evs) {
        let mut vols = svc().unwrap().vols.write().unwrap();
        let Some(v) = vols.iter_mut().find(|v| v.root == root) else {
            return;
        };
        if ev == WatchEvent::HistoryDone {
            v.caught_up = true;
            finished_catch_up = true;
            if let Some(t) = STARTED.get() {
                *CAUGHT_UP_AFTER.lock().unwrap() = Some(t.elapsed());
            }
        }
        v.idx.apply(ev);
    }
    if finished_catch_up {
        return_free_memory();
        set_status(ready_status()); // windows refill folder sizes they couldn't read meanwhile
    }
}

unsafe extern "C" {
    fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
}

/// Replaying changes allocates and frees a lot; hand the freed pages back to macOS so they
/// don't count against Ferrite's memory.
pub(crate) fn return_free_memory() {
    // SAFETY: a null zone means "all zones"; goal 0 means "as much as possible".
    unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
}

/// A failed rebuild is retried at most once an hour.
fn retry_ok(root: &Path) -> bool {
    static LAST: Mutex<Vec<(PathBuf, std::time::Instant)>> = Mutex::new(Vec::new());
    let mut last = LAST.lock().unwrap();
    if let Some((_, t)) = last.iter().find(|(r, _)| r == root)
        && t.elapsed() < Duration::from_secs(3600)
    {
        return false;
    }
    last.retain(|(r, _)| r != root);
    last.push((root.to_path_buf(), std::time::Instant::now()));
    true
}

enum Cmd {
    Add(PathBuf),
    Remove(PathBuf),
    /// Settings › Search › Rebuild Index: every volume, in the background.
    Rebuild,
}

struct Service {
    vols: RwLock<Vec<Volume>>,
    status: Mutex<Status>,
    cmd: Mutex<Sender<Cmd>>,
    current_query: Mutex<Option<Arc<AtomicBool>>>,
}

static SERVICE: OnceLock<Service> = OnceLock::new();
static STARTED: OnceLock<std::time::Instant> = OnceLock::new();
static READY_AFTER: OnceLock<Duration> = OnceLock::new();

/// How long the index took to become ready after launch (load, or build + load), in ms.
pub fn ready_ms() -> Option<f64> {
    READY_AFTER.get().map(|d| d.as_secs_f64() * 1000.0)
}

/// How this process uses an index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum IndexMode {
    /// A test run without its own index folder: no index at all (searches find nothing), so a
    /// test never builds a whole-disk index or touches the owner's.
    Off,
    /// Map and search the index files in this folder; never build, refresh, lock, write, swap or
    /// delete anything there (benchmarks against the owner's real index).
    ReadOnly(PathBuf),
    ReadWrite(PathBuf),
}

/// `FERRITE_INDEX_DIR` (+ `FERRITE_INDEX_READONLY=1`) choose the index in test mode only. A
/// test run may open the owner's real index only read-only.
pub(crate) fn index_mode(over: Option<PathBuf>, read_only: bool, testing: bool, home: &Path) -> IndexMode {
    let real = home.join("Library/Application Support/Ferrite");
    if !testing {
        return IndexMode::ReadWrite(real);
    }
    match over {
        None => IndexMode::Off,
        Some(d) if read_only => IndexMode::ReadOnly(d),
        Some(d) if same_folder(&d, &real) => {
            eprintln!("Ferrite: a test run may open the real index only with FERRITE_INDEX_READONLY=1");
            IndexMode::Off
        }
        Some(d) => IndexMode::ReadWrite(d),
    }
}

/// Whether `a` and `b` name the same folder however they are spelled (symlinks, `..`, case):
/// by device and inode when both exist, else by resolved parent and case-insensitive name.
fn same_folder(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    if let (Ok(x), Ok(y)) = (std::fs::metadata(a), std::fs::metadata(b)) {
        return x.dev() == y.dev() && x.ino() == y.ino();
    }
    let resolved = |p: &Path| -> String {
        let full = std::fs::canonicalize(p).unwrap_or_else(|_| {
            match (p.parent().and_then(|d| std::fs::canonicalize(d).ok()), p.file_name()) {
                (Some(d), Some(n)) => d.join(n),
                _ => p.to_path_buf(),
            }
        });
        full.to_string_lossy().to_lowercase()
    };
    resolved(a) == resolved(b)
}

static MODE: OnceLock<IndexMode> = OnceLock::new();

pub(crate) fn mode() -> &'static IndexMode {
    MODE.get_or_init(|| {
        let testing = cfg!(test) || super::util::background_mode();
        let read_only = testing && std::env::var_os("FERRITE_INDEX_READONLY").is_some_and(|v| v == "1");
        index_mode(super::util::test_override("FERRITE_INDEX_DIR"), read_only, testing, &home())
    })
}

fn read_only() -> bool {
    matches!(mode(), IndexMode::ReadOnly(_))
}

/// Where index files live (only asked when the index is on).
fn index_dir() -> PathBuf {
    match mode() {
        IndexMode::ReadOnly(d) | IndexMode::ReadWrite(d) => d.clone(),
        // Never used (no volume is added); a path that can't hold anyone's index.
        IndexMode::Off => PathBuf::from("/nonexistent/ferrite-index-off"),
    }
}

fn test_roots() -> Option<Vec<PathBuf>> {
    std::env::var_os("FERRITE_INDEX_ROOTS").map(|r| std::env::split_paths(&r).collect())
}

/// The volumes to index: `FERRITE_INDEX_ROOTS` (colon-separated, for tests) or the boot volume
/// plus local mounted volumes.
fn initial_roots() -> Vec<PathBuf> {
    if let Some(r) = test_roots() {
        return r;
    }
    let mut v = vec![PathBuf::from("/")];
    v.extend(
        super::volumes::local_volumes()
            .into_iter()
            .filter(|p| p != Path::new("/")),
    );
    v
}

fn hex(b: &[u8; 16]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Volume UUID, or (for test folders) a stable hash of the path.
fn uuid_for(root: &Path) -> [u8; 16] {
    let is_test_folder = test_roots().is_some_and(|r| r.iter().any(|p| p == root));
    if !is_test_folder && let Some(u) = super::volumes::volume_uuid(root) {
        return u;
    }
    let mut h: u128 = 0x6c62272e07bb014262b821756295c58d;
    for b in root.as_os_str().as_encoded_bytes() {
        h = (h ^ *b as u128).wrapping_mul(0x0000000001000000000000000000013B);
    }
    h.to_le_bytes()
}

pub fn start() {
    STARTED.get_or_init(std::time::Instant::now);
    let (tx, rx) = channel();
    let svc = Service {
        vols: RwLock::new(Vec::new()),
        status: Mutex::new(Status::Starting),
        cmd: Mutex::new(tx.clone()),
        current_query: Mutex::new(None),
    };
    if SERVICE.set(svc).is_err() {
        return;
    }
    if *mode() == IndexMode::Off {
        set_status(Status::Unavailable("no index in this test run".into()));
        return;
    }
    for r in initial_roots() {
        let _ = tx.send(Cmd::Add(r));
    }
    let _ = std::thread::Builder::new()
        .name("ferrite-index".into())
        .spawn(move || run(rx));
}

fn svc() -> Option<&'static Service> {
    SERVICE.get()
}

fn set_status(s: Status) {
    if matches!(s, Status::Ready { .. })
        && let Some(t) = STARTED.get()
    {
        let _ = READY_AFTER.set(t.elapsed());
    }
    if let Some(svc) = svc() {
        *svc.status.lock().unwrap() = s;
    }
    dispatch2::DispatchQueue::main().exec_async(super::window::refresh_all_status);
}

pub fn status() -> Status {
    svc()
        .map(|s| s.status.lock().unwrap().clone())
        .unwrap_or(Status::Starting)
}

/// When the current first scan started (for its time-left estimate).
static SCAN_STARTED: Mutex<Option<std::time::Instant>> = Mutex::new(None);

/// The status bar's progress bar (first scan only) and text ("" once ready).
pub fn progress() -> (Option<f64>, String) {
    match status() {
        Status::Indexing { entries, estimate } => {
            let secs = SCAN_STARTED.lock().unwrap().map_or(0.0, |t| t.elapsed().as_secs_f64());
            crate::model::scan_progress(entries, estimate, secs)
        }
        _ => (None, status_text()),
    }
}

/// About how many items a first scan of `root` will find: the file system's count of files in
/// use. The boot volume's scan also covers the Data volume (through its firmlinks).
pub(crate) fn estimate_items(root: &Path) -> Option<u64> {
    let used = |p: &Path| -> Option<u64> {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
        // SAFETY: statfs fills a plain struct; c is a valid C string.
        let mut st: libc::statfs = unsafe { std::mem::zeroed() };
        (unsafe { libc::statfs(c.as_ptr(), &mut st) } == 0).then(|| st.f_files.saturating_sub(st.f_ffree))
    };
    if root == Path::new("/") {
        let data = used(Path::new("/System/Volumes/Data")).unwrap_or(0);
        return used(root).map(|n| n + data);
    }
    used(root)
}

/// Text for the status bar while indexing ("" once ready).
pub fn status_text() -> String {
    match status() {
        Status::Indexing { entries, estimate } => crate::model::scan_progress(entries, estimate, 0.0).1,
        Status::Starting => "Preparing search…".into(),
        Status::Ready { .. } => String::new(),
        Status::Refreshing { .. } => "Rebuilding the search index in the background…".into(),
        Status::Unavailable(why) => format!("Search unavailable: {why}"),
    }
}

pub fn group(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// A volume was mounted (tests only index volumes named "FerriteTest…").
pub fn add_volume(root: PathBuf) {
    let allowed = test_roots().is_none()
        || root
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with("FerriteTest"));
    if let (Some(s), true, false) = (svc(), allowed, *mode() == IndexMode::Off) {
        let _ = s.cmd.lock().unwrap().send(Cmd::Add(root));
    }
}

/// Build every volume's index again in the background (searches keep using the old one until
/// the new one is ready). False when there's no index to rebuild.
pub fn rebuild_all() -> bool {
    match svc() {
        Some(s) if !read_only() && *mode() != IndexMode::Off => s.cmd.lock().unwrap().send(Cmd::Rebuild).is_ok(),
        _ => false,
    }
}

/// (items in the index, bytes its files take on disk); None without an index.
pub fn index_usage() -> Option<(u64, u64)> {
    if *mode() == IndexMode::Off {
        return None;
    }
    let entries = svc()?.vols.try_read().ok()?.iter().map(|v| v.idx.base.len() as u64).sum();
    let bytes = std::fs::read_dir(index_dir())
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("index-"))
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum();
    Some((entries, bytes))
}

/// Test hook: show a first scan at `entries` of `estimate` items, started `secs` ago.
pub fn test_fake_scan(entries: u64, estimate: Option<u64>, secs: u64) {
    *SCAN_STARTED.lock().unwrap() = std::time::Instant::now().checked_sub(Duration::from_secs(secs));
    set_status(Status::Indexing { entries, estimate });
}

/// Test hook: put back the real status after `test_fake_scan`.
pub fn test_end_fake_scan() {
    if *mode() == IndexMode::Off {
        set_status(Status::Unavailable("no index in this test run".into()));
    } else if svc().is_some() {
        set_status(ready_status());
    }
}

/// A volume was unmounted: drop it from queries right away.
pub fn remove_volume(root: PathBuf) {
    // The service thread drops it (the main thread never takes the index's write lock).
    if let Some(s) = svc() {
        let _ = s.cmd.lock().unwrap().send(Cmd::Remove(root));
    }
}

/// Run `q` over every volume off the main thread; the previous query is cancelled.
pub fn query(q: Query, limit: usize, done: impl FnOnce(Results) + 'static) {
    let Some(s) = svc() else { return };
    let cancel = Arc::new(AtomicBool::new(false));
    if let Some(old) = s.current_query.lock().unwrap().replace(cancel.clone()) {
        old.store(true, Ordering::Relaxed);
    }
    in_background(
        move || {
            let start = std::time::Instant::now();
            let vols = svc().unwrap().vols.read().unwrap();
            let mut rows = Vec::new();
            let mut total = 0;
            for v in vols.iter() {
                let r = query::search(&v.idx, &q, limit, &cancel);
                total += r.total;
                rows.extend(r.rows);
            }
            rows.truncate(limit);
            Results {
                rows,
                total,
                elapsed: start.elapsed(),
            }
        },
        done,
    );
}

/// Run `f` over every volume's index under the read lock (background threads only; keep it
/// short, the service thread waits for it to apply live changes).
pub fn with_indexes<T>(f: impl FnOnce(&[&Index<MappedIndex>]) -> T) -> Option<T> {
    let vols = svc()?.vols.read().ok()?;
    let v: Vec<&Index<MappedIndex>> = vols.iter().map(|v| &v.idx).collect();
    Some(f(&v))
}

fn volume_for<'a>(vols: &'a [Volume], path: &Path) -> Option<&'a Volume> {
    vols.iter()
        .filter(|v| path.starts_with(&v.root))
        .max_by_key(|v| v.root.as_os_str().len())
}

/// An index already covers `path`. Main thread: never waits (false while the list is busy).
pub fn covers(path: &Path) -> bool {
    svc().and_then(|s| s.vols.try_read().ok()).is_some_and(|v| volume_for(&v, path).is_some())
}

/// (logical, allocated) bytes under a folder, from the index.
pub fn folder_size(path: &Path) -> Option<(u64, u64)> {
    let vols = svc()?.vols.try_read().ok()?; // main thread: never wait; "--" this time
    volume_for(&vols, path)?.idx.rollup(path)
}

/// Number of items under a folder (for Get Info).
pub fn item_count(path: &Path) -> Option<u64> {
    let vols = svc()?.vols.try_read().ok()?;
    let v = volume_for(&vols, path)?;
    index::lookup(&v.idx.base, path).map(|id| v.idx.base.subtree(id).len() as u64 - 1)
}

/// Logical sizes of the folders directly inside `dir` (None while it isn't indexed yet).
pub fn child_folder_sizes(dir: &Path) -> Option<std::collections::HashMap<String, u64>> {
    let vols = svc()?.vols.try_read().ok()?;
    Some(volume_for(&vols, dir)?.idx.child_folder_sizes(dir))
}

/// The newest files across every volume, off the main thread.
pub fn recents(limit: usize, done: impl FnOnce(Vec<index::OvEntry>) + 'static) {
    if svc().is_none() {
        done(Vec::new());
        return;
    }
    in_background(
        move || {
            let vols = svc().unwrap().vols.read().unwrap();
            let cancel = AtomicBool::new(false);
            let mut rows: Vec<index::OvEntry> = vols
                .iter()
                .flat_map(|v| query::recents(&v.idx, &home(), limit, &cancel).rows)
                .collect();
            rows.sort_by_key(|e| std::cmp::Reverse(e.mtime.max(e.added)));
            rows.truncate(limit);
            rows
        },
        done,
    );
}

// ---------- the service thread ----------

/// Diagnostics: overlay folder count and the biggest overlay folders.
pub fn overlay_report() -> String {
    let Some(s) = svc() else { return String::new() };
    let vols = s.vols.read().unwrap();
    vols.iter()
        .flat_map(|v| v.idx.overlay_top_dirs(12))
        .map(|(p, n)| format!("{n} {}", p.display()))
        .collect::<Vec<_>>()
        .join(" ; ")
}

/// Overlay entries across volumes (changes held in memory since each base was written).
pub fn overlay_len() -> usize {
    svc()
        .and_then(|s| {
            s.vols
                .read()
                .ok()
                .map(|v| v.iter().map(|x| x.idx.overlay_len()).sum())
        })
        .unwrap_or(0)
}

fn ready_status() -> Status {
    if let Some((root, why, _)) = FAILED.lock().unwrap().first() {
        return Status::Unavailable(format!("{} ({why})", root.display()));
    }
    let entries = svc()
        .unwrap()
        .vols
        .read()
        .unwrap()
        .iter()
        .map(|v| v.idx.base.len() as u64)
        .sum();
    Status::Ready { entries }
}

fn run(rx: Receiver<Cmd>) {
    loop {
        let mut changed = false;
        while let Ok(cmd) = rx.try_recv() {
            changed = true;
            match cmd {
                Cmd::Add(root) => {
                    let already = svc()
                        .unwrap()
                        .vols
                        .read()
                        .unwrap()
                        .iter()
                        .any(|v| v.root == root);
                    if !already {
                        add_or_record_failure(&root);
                    }
                }
                Cmd::Remove(root) => {
                    svc()
                        .unwrap()
                        .vols
                        .write()
                        .unwrap()
                        .retain(|v| v.root != root);
                    FAILED.lock().unwrap().retain(|(r, _, _)| *r != root);
                }
                Cmd::Rebuild => {
                    let roots: Vec<PathBuf> =
                        svc().unwrap().vols.read().unwrap().iter().map(|v| v.root.clone()).collect();
                    for r in roots {
                        refresh_volume(&r);
                    }
                }
            }
        }
        if changed {
            set_status(ready_status());
        }
        let roots: Vec<PathBuf> = svc()
            .unwrap()
            .vols
            .read()
            .unwrap()
            .iter()
            .map(|v| v.root.clone())
            .collect();
        for root in &roots {
            apply_pending(root);
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let policy = refresh_policy();
        let (refresh, compact): (Vec<PathBuf>, Vec<PathBuf>) = {
            let vols = svc().unwrap().vols.read().unwrap();
            (
                vols.iter()
                    .filter(|v| {
                        // Not while replaying our own backlog: that I/O would compete with it.
                        v.caught_up
                            && v.idx.refresh_wanted().is_some_and(|k| {
                            let last = read_meta(&v.root).last_refresh_unix;
                            index::decide_refresh(k, now, v.last_event, last, &policy)
                                == index::RefreshStep::Start
                        })
                    })
                    .map(|v| v.root.clone())
                    .collect(),
                vols.iter()
                    .filter(|v| {
                        v.caught_up && v.idx.refresh_wanted().is_none() && v.idx.needs_compaction(now)
                    })
                    .map(|v| v.root.clone())
                    .filter(|r| retry_ok(r))
                    .collect(),
            )
        };
        // A read-only index is used as it is: never refreshed or compacted.
        let (refresh, compact) = if read_only() { (Vec::new(), Vec::new()) } else { (refresh, compact) };
        for root in refresh.into_iter().chain(compact) {
            // FSEvents lost track (or the base is old): build a fresh file in the background
            // helper while the current index keeps answering, then swap. Never delete first.
            refresh_volume(&root);
        }
        // Volumes that failed to index are retried every 10 minutes.
        let retry: Vec<PathBuf> = {
            let mut f = FAILED.lock().unwrap();
            let due: Vec<PathBuf> = f
                .iter()
                .filter(|(_, _, t)| t.elapsed() > Duration::from_secs(600))
                .map(|(r, _, _)| r.clone())
                .collect();
            f.retain(|(r, _, _)| !due.contains(r));
            due
        };
        for root in retry {
            add_or_record_failure(&root);
            set_status(ready_status());
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Refresh timing (env overrides are for background tests only).
fn refresh_policy() -> index::RefreshPolicy {
    let env = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<u64>().ok());
    let mut p = index::RefreshPolicy::default();
    if let Some(q) = env("FERRITE_REFRESH_QUIET_SECS") {
        p.quiet_secs = q;
    }
    if let Some(g) = env("FERRITE_REFRESH_GAP_SECS") {
        p.deferred_gap_secs = g;
        p.lost_gap_secs = g;
    }
    p
}

/// Rebuild one volume's index in the background helper and swap it in. The time is recorded
/// even when the build fails, so a failing disk can't make it rebuild over and over.
fn refresh_volume(root: &Path) {
    if read_only() {
        return;
    }
    let mut meta = read_meta(root);
    meta.last_refresh_unix = Some(unix_now());
    save_meta(root, &meta);
    let ok = build_with_helper(root, &index_file(root), &uuid_for(root), Priority::Background).is_ok();
    if ok && let Some(v) = open_volume(root, None) {
        let mut vols = svc().unwrap().vols.write().unwrap();
        vols.retain(|x| x.root != root);
        vols.push(v);
    }
    return_free_memory(); // the old mapping and overlay were just dropped
    set_status(ready_status());
}

/// Test hook: feed `ev` to every volume (or the one at `root`) as if FSEvents sent it.
pub fn test_inject(root: Option<&Path>, ev: WatchEvent) {
    let Some(s) = svc() else { return };
    for v in s.vols.read().unwrap().iter() {
        if root.is_none_or(|r| r == v.root) {
            let _ = v.test_tx.lock().unwrap().send(ev.clone());
        }
    }
}

fn index_file(root: &Path) -> PathBuf {
    index_dir().join(format!("index-{}.fidx", hex(&uuid_for(root))))
}

static FAILED: Mutex<Vec<(PathBuf, String, std::time::Instant)>> = Mutex::new(Vec::new());

fn add_or_record_failure(root: &Path) {
    match load_or_build(root) {
        Ok(v) => svc().unwrap().vols.write().unwrap().push(v),
        Err(why) => {
            eprintln!("Ferrite: can't index {}: {why}", root.display());
            let mut f = FAILED.lock().unwrap();
            f.retain(|(r, _, _)| r != root);
            f.push((root.to_path_buf(), why, std::time::Instant::now()));
        }
    }
}

/// What decides whether an existing index file can be used as is.
pub(crate) struct IndexCheck<'a> {
    pub index_root: &'a Path,
    pub root: &'a Path,
    pub saved_db: Option<&'a str>,
    pub current_db: Option<&'a str>,
    pub built_without_fda: bool,
    pub has_fda_now: bool,
    pub saved_event_id: u64,
    pub current_event_id: u64,
}

/// Why an index file must be rebuilt (None = it's good). Replaying changes from a saved event
/// id is only valid on the same mount point and the same FSEvents history.
pub(crate) fn rebuild_reason(c: &IndexCheck) -> Option<&'static str> {
    if c.index_root != c.root {
        return Some("the disk is mounted somewhere else now");
    }
    if let (Some(saved), Some(now)) = (c.saved_db, c.current_db)
        && saved != now
    {
        return Some("the disk's change history was reset");
    }
    if c.saved_event_id != index::SINCE_NOW && c.saved_event_id > c.current_event_id {
        return Some("the saved change position is ahead of the system's");
    }
    if c.built_without_fda && c.has_fda_now {
        return Some("Full Disk Access was granted since the last scan");
    }
    None
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct IndexMeta {
    fsevents_db: Option<String>,
    built_without_fda: bool,
    /// When this volume was last refreshed in the background (Unix seconds).
    #[serde(default)]
    last_refresh_unix: Option<u64>,
}

fn meta_file(root: &Path) -> PathBuf {
    index_file(root).with_extension("meta.json")
}

fn read_meta(root: &Path) -> IndexMeta {
    std::fs::read_to_string(meta_file(root))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn write_meta(root: &Path) {
    let meta = IndexMeta {
        fsevents_db: index::fsevents_db_uuid(root),
        built_without_fda: root == Path::new("/") && !has_full_disk_access(),
        last_refresh_unix: read_meta(root).last_refresh_unix,
    };
    save_meta(root, &meta);
}

fn save_meta(root: &Path, meta: &IndexMeta) {
    if read_only() {
        return;
    }
    if let Ok(s) = serde_json::to_string(meta) {
        let _ = std::fs::write(meta_file(root), s);
    }
}

/// Open the volume's index, or (re)build it with the helper process first.
fn load_or_build(root: &Path) -> Result<Volume, String> {
    let is_test_root = test_roots().is_some_and(|r| r.iter().any(|p| p == root));
    if !is_test_root && super::volumes::volume_uuid(root).is_none() {
        // Without an id, two different disks with the same name would share one index file.
        return Err(format!("{} has no volume ID", root.display()));
    }
    let uuid = uuid_for(root);
    let file = index_file(root);
    let mut usable = false;
    let rebuild = match open(&file, uuid) {
        Err(_) => Some("no usable index file"),
        Ok(m) => {
            usable = true;
            let meta = read_meta(root);
            let current_db = index::fsevents_db_uuid(root);
            rebuild_reason(&IndexCheck {
                index_root: &m.header().root,
                root,
                saved_db: meta.fsevents_db.as_deref(),
                current_db: current_db.as_deref(),
                built_without_fda: meta.built_without_fda,
                has_fda_now: has_full_disk_access(),
                saved_event_id: m.header().last_event_id,
                current_event_id: index::current_event_id(),
            })
        }
    };
    if let Some(why) = rebuild {
        if usable {
            // The old file still answers searches; its saved change position can't be trusted,
            // so watch from now and refresh it in the background when the disk is quiet.
            eprintln!("Ferrite: will refresh {} ({why})", root.display());
            let mut v = open_volume(root, Some(index::SINCE_NOW))
                .ok_or_else(|| "the index file couldn't be opened".to_string())?;
            v.idx.apply(WatchEvent::HistoryLost);
            return Ok(v);
        }
        if read_only() {
            return Err(format!("no usable index (read-only: {why})"));
        }
        eprintln!("Ferrite: indexing {} ({why})", root.display());
        // Nothing to search yet: the user is waiting, so utility priority (threads still capped).
        build_with_helper(root, &file, &uuid, Priority::Utility)?;
    }
    open_volume(root, None).ok_or_else(|| "the index file couldn't be opened".to_string())
}

/// Map the volume's index file and start replaying changes from its saved event id.
fn open_volume(root: &Path, since_override: Option<u64>) -> Option<Volume> {
    let mapped = open(&index_file(root), uuid_for(root)).ok()?;
    let since = since_override.unwrap_or(mapped.header().last_event_id);
    let created = mapped.header().created_unix;
    let (tx, events) = channel();
    let exclude = index::ScanOptions::for_volume(root).exclude;
    let test_tx = Mutex::new(tx.clone());
    let watcher = VolumeWatcher::start_excluding(root, since, exclude, tx);
    // Nothing will be replayed without a watcher, or when watching from now on.
    let caught_up = watcher.is_none() || since == index::SINCE_NOW;
    Some(Volume {
        root: root.to_path_buf(),
        idx: {
            let mut idx = Index::new(mapped, created);
            // Folders search hides by default: track their sizes, not their (churning) listings.
            idx.set_excluded(index::ScanOptions::for_volume(root).exclude);
            idx.set_size_only_areas(vec![
                PathBuf::from("/System"),
                PathBuf::from("/Library"),
                PathBuf::from("/private"),
                PathBuf::from("/usr"),
                home().join("Library"),
                // Trashing big folders (apps, projects) moves whole trees here; listing them
                // would put millions of entries in memory. Search hides the Trash anyway.
                home().join(".Trash"),
                PathBuf::from("/.Trashes"),
            ]);
            idx
        },
        events: Mutex::new(events),
        _watcher: Mutex::new(watcher),
        caught_up,
        last_event: unix_now(),
        test_tx,
    })
}

fn helper_path() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    exe.parent()
        .map(|d| d.join("ferrite-indexer"))
        .unwrap_or_else(|| PathBuf::from("ferrite-indexer"))
}

#[derive(Clone, Copy, PartialEq)]
enum Priority {
    /// A refresh or compaction: efficiency cores, throttled I/O.
    Background,
    /// A first build with nothing to search yet.
    Utility,
}

/// Wait while another build of `file` holds its lock (another Ferrite, or a crashed run's
/// helper still finishing).
fn wait_for_build_lock(file: &Path) {
    use std::os::fd::AsRawFd;
    if read_only() {
        return;
    }
    let mut name = file.as_os_str().to_owned();
    name.push(".lock");
    let Ok(f) = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(PathBuf::from(name))
    else {
        return;
    };
    // SAFETY: valid descriptor; blocks until the other build releases the lock.
    unsafe {
        libc::flock(f.as_raw_fd(), libc::LOCK_EX);
        libc::flock(f.as_raw_fd(), libc::LOCK_UN);
    }
}

fn build_with_helper(
    root: &Path,
    file: &Path,
    uuid: &[u8; 16],
    priority: Priority,
) -> Result<(), String> {
    if read_only() {
        return Err("the index is read-only in this run".into());
    }
    let dir = file.parent().ok_or("bad index path")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("can't create {}: {e}", dir.display()))?;
    let before: u64 = svc()
        .unwrap()
        .vols
        .read()
        .unwrap()
        .iter()
        .map(|v| v.idx.base.len() as u64)
        .sum();
    let refreshing = before > 0 && priority == Priority::Background;
    let estimate = if refreshing { None } else { estimate_items(root).map(|n| before + n) };
    if !refreshing {
        *SCAN_STARTED.lock().unwrap() = Some(std::time::Instant::now());
    }
    let progress = |entries: u64| {
        if refreshing {
            Status::Refreshing { entries }
        } else {
            Status::Indexing { entries, estimate }
        }
    };
    set_status(progress(before));
    let mut child = Command::new(helper_path())
        .arg("--priority")
        .arg(if priority == Priority::Background { "background" } else { "utility" })
        .arg(root)
        .arg(file)
        .arg(hex(uuid))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("the indexing helper couldn't start ({e})"))?;
    let out = BufReader::new(child.stdout.take().ok_or("no helper output")?);
    let mut result: Result<(), String> = Err("the indexing helper stopped unexpectedly".into());
    let mut last_shown = std::time::Instant::now();
    for line in out.lines().map_while(Result::ok) {
        if let Some(n) = line
            .strip_prefix("entries ")
            .and_then(|n| n.parse::<u64>().ok())
        {
            if last_shown.elapsed() > Duration::from_millis(900) {
                set_status(progress(if refreshing { before } else { before + n }));
                last_shown = std::time::Instant::now();
            }
        } else if line == "busy" {
            // Someone else is building this very file: wait for it and use theirs.
            wait_for_build_lock(file);
            let _ = child.wait();
            return if open(file, *uuid).is_ok() {
                Ok(())
            } else {
                Err("another build of this index failed".into())
            };
        } else if line.starts_with("done ") {
            result = Ok(());
            break;
        } else if let Some(e) = line.strip_prefix("error") {
            result = Err(format!("indexing failed:{e}"));
            break;
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    if result.is_ok() {
        write_meta(root);
    }
    result
}

// ---------- Full Disk Access ----------

/// True if Ferrite can read a location only Full Disk Access unlocks.
pub fn has_full_disk_access() -> bool {
    match std::fs::File::open("/Library/Application Support/com.apple.TCC/TCC.db") {
        Ok(_) => true,
        Err(e) => !matches!(e.raw_os_error(), Some(libc::EPERM) | Some(libc::EACCES)),
    }
}

/// First launch without Full Disk Access: explain and offer System Settings (once).
pub fn maybe_prompt_full_disk_access(mtm: objc2_foundation::MainThreadMarker) {
    use super::util::ns;
    let defaults = super::util::defaults();
    if background_mode() || has_full_disk_access() || defaults.boolForKey(&ns("fdaPromptShown")) {
        return;
    }
    defaults.setBool_forKey(true, &ns("fdaPromptShown"));
    let alert = objc2_app_kit::NSAlert::new(mtm);
    alert.setMessageText(&ns("Let Ferrite search your whole Mac"));
    alert.setInformativeText(&ns(
        "Ferrite needs Full Disk Access to search your whole Mac and to show what's in the Trash. Without it, the Trash looks empty and some folders (like Mail and Messages) can't be indexed.\n\nIn System Settings, turn on Ferrite under Privacy & Security → Full Disk Access.",
    ));
    alert.addButtonWithTitle(&ns("Open System Settings"));
    alert.addButtonWithTitle(&ns("Not Now"));
    if alert.runModal() == objc2_app_kit::NSAlertFirstButtonReturn
        && let Some(url) = objc2_foundation::NSURL::URLWithString(&ns(
            "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles",
        ))
    {
        objc2_app_kit::NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

#[cfg(test)]
mod index_mode_tests {
    use super::{IndexMode, index_mode, mode};
    use std::path::{Path, PathBuf};

    fn real(home: &Path) -> PathBuf {
        home.join("Library/Application Support/Ferrite")
    }

    #[test]
    fn a_normal_run_uses_the_real_index_read_write() {
        let h = Path::new("/Users/someone");
        assert_eq!(index_mode(None, false, false, h), IndexMode::ReadWrite(real(h)));
        // Test-only variables mean nothing outside test mode.
        assert_eq!(index_mode(Some("/tmp/x".into()), true, false, h), IndexMode::ReadWrite(real(h)));
    }

    #[test]
    fn a_test_run_without_an_index_folder_builds_no_index() {
        assert_eq!(index_mode(None, false, true, Path::new("/Users/someone")), IndexMode::Off);
        assert_eq!(index_mode(None, true, true, Path::new("/Users/someone")), IndexMode::Off);
        // Unit tests are test runs too.
        assert_eq!(mode(), &IndexMode::Off);
    }

    #[test]
    fn a_test_run_uses_its_own_folder_or_reads_one_read_only() {
        let h = Path::new("/Users/someone");
        let t = PathBuf::from("/tmp/idx");
        assert_eq!(index_mode(Some(t.clone()), false, true, h), IndexMode::ReadWrite(t.clone()));
        assert_eq!(index_mode(Some(t.clone()), true, true, h), IndexMode::ReadOnly(t));
        // The owner's real index is only ever opened read-only by a test run.
        assert_eq!(index_mode(Some(real(h)), true, true, h), IndexMode::ReadOnly(real(h)));
        assert_eq!(index_mode(Some(real(h)), false, true, h), IndexMode::Off);
    }

    #[test]
    fn other_spellings_of_the_real_folder_never_get_read_write() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let real = real(&home);
        std::fs::create_dir_all(&real).unwrap();
        let link = t.path().join("link-to-index");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let dotdot = home.join("Library/Application Support/../Application Support/Ferrite");
        let upper = home.join("Library/Application Support/FERRITE");
        for spelling in [link, dotdot, upper] {
            assert_eq!(index_mode(Some(spelling.clone()), false, true, &home), IndexMode::Off, "{spelling:?}");
        }
        // Not yet created: compared by resolved parent and (case-insensitive) name.
        let fresh = t.path().join("home2");
        std::fs::create_dir_all(fresh.join("Library/Application Support")).unwrap();
        let odd = fresh.join("Library/./Application Support/ferrite");
        assert_eq!(index_mode(Some(odd), false, true, &fresh), IndexMode::Off);
        // A real temp folder elsewhere is still fine.
        let other = t.path().join("idx");
        std::fs::create_dir_all(&other).unwrap();
        assert_eq!(index_mode(Some(other.clone()), false, true, &home), IndexMode::ReadWrite(other));
    }
}

#[cfg(test)]
mod tests {
    use super::{IndexCheck, rebuild_reason};
    use std::path::Path;

    fn ok() -> IndexCheck<'static> {
        IndexCheck {
            index_root: Path::new("/Volumes/Disk"),
            root: Path::new("/Volumes/Disk"),
            saved_db: Some("AAA"),
            current_db: Some("AAA"),
            built_without_fda: false,
            has_fda_now: true,
            saved_event_id: 100,
            current_event_id: 200,
        }
    }

    #[test]
    fn index_kept_when_nothing_changed() {
        assert_eq!(rebuild_reason(&ok()), None);
        // Older index files have no record of the history database: keep them.
        assert_eq!(
            rebuild_reason(&IndexCheck {
                saved_db: None,
                ..ok()
            }),
            None
        );
    }

    #[test]
    fn index_rebuilt_when_its_identity_or_history_changed() {
        let remounted = IndexCheck {
            root: Path::new("/Volumes/Disk 1"),
            ..ok()
        };
        assert!(
            rebuild_reason(&remounted).is_some(),
            "mounted somewhere else"
        );
        let new_db = IndexCheck {
            current_db: Some("BBB"),
            ..ok()
        };
        assert!(
            rebuild_reason(&new_db).is_some(),
            "change history reset or other Mac"
        );
        let ahead = IndexCheck {
            saved_event_id: 500,
            ..ok()
        };
        assert!(
            rebuild_reason(&ahead).is_some(),
            "saved position beyond the system's"
        );
        let granted = IndexCheck {
            built_without_fda: true,
            ..ok()
        };
        assert!(
            rebuild_reason(&granted).is_some(),
            "Full Disk Access granted since"
        );
        let still_denied = IndexCheck {
            built_without_fda: true,
            has_fda_now: false,
            ..ok()
        };
        assert_eq!(rebuild_reason(&still_denied), None);
    }
}
