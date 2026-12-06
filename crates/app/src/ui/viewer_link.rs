//! Ferrite's side of the Ferrite Viewer: at most one child process (`Ferrite --viewer`, the same
//! executable, so it inherits Full Disk Access) that Ferrite hands files to over its stdin.
//!
//! Protocol: one line per message, fields separated by tabs. Inside a field `\` is written `\\`,
//! a tab `\t`, a newline `\n` and a carriage return `\r`, so any path fits on one line.
//! - Ferrite → viewer: `open\t<path>\t<name|modified|created|added|size|kind>\t<asc|desc>`.
//!   The viewer exits when its stdin closes (Ferrite quit or died).
//! - Viewer → Ferrite: `ok` (one per `open`, once handled), `reveal\t<path>` (Show in Ferrite),
//!   `closed` (its last window closed; it exits right after).
//!
//! `ok` lets Ferrite notice an `open` that crossed a `closed` on the way: unacknowledged opens
//! are re-sent to a new viewer.
//!
//! Test driver: the child never runs Ferrite's own `FERRITE_TEST_SCRIPT`. It runs
//! `FERRITE_VIEWER_TEST_SCRIPT` instead (if set) and appends to `FERRITE_VIEWER_TEST_OUT`, or
//! else to the same `FERRITE_TEST_OUT` with `"process":"viewer"` in every line.

use fs_core::SortKey;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Out {
    /// One `open` was handled.
    Opened,
    Reveal(PathBuf),
    Closed,
}

pub fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '\t' => o.push_str("\\t"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            c => o.push(c),
        }
    }
    o
}

pub fn unescape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            o.push(c);
            continue;
        }
        match it.next() {
            Some('t') => o.push('\t'),
            Some('n') => o.push('\n'),
            Some('r') => o.push('\r'),
            Some(other) => o.push(other),
            None => o.push('\\'),
        }
    }
    o
}

pub fn sort_name(k: SortKey) -> &'static str {
    match k {
        SortKey::Name => "name",
        SortKey::Modified => "modified",
        SortKey::Created => "created",
        SortKey::Added => "added",
        SortKey::Size => "size",
        SortKey::Kind => "kind",
    }
}

fn parse_sort(s: &str) -> Option<SortKey> {
    Some(match s {
        "name" => SortKey::Name,
        "modified" => SortKey::Modified,
        "created" => SortKey::Created,
        "added" => SortKey::Added,
        "size" => SortKey::Size,
        "kind" => SortKey::Kind,
        _ => return None,
    })
}

pub fn encode_open(path: &Path, sort: SortKey, ascending: bool) -> String {
    format!(
        "open\t{}\t{}\t{}\n",
        escape(&path.to_string_lossy()),
        sort_name(sort),
        if ascending { "asc" } else { "desc" }
    )
}

pub fn encode_reveal(path: &Path) -> String {
    format!("reveal\t{}\n", escape(&path.to_string_lossy()))
}

/// A line the viewer wrote (without its newline).
pub fn parse_out(line: &str) -> Option<Out> {
    match line.split_once('\t') {
        Some(("reveal", p)) => Some(Out::Reveal(PathBuf::from(unescape(p)))),
        None if line == "closed" => Some(Out::Closed),
        None if line == "ok" => Some(Out::Opened),
        _ => None,
    }
}

/// An `open` line Ferrite wrote (without its newline).
pub fn parse_open(line: &str) -> Option<(PathBuf, SortKey, bool)> {
    let mut f = line.split('\t');
    if f.next()? != "open" {
        return None;
    }
    let path = PathBuf::from(unescape(f.next()?));
    let sort = parse_sort(f.next()?)?;
    let asc = match f.next()? {
        "asc" => true,
        "desc" => false,
        _ => return None,
    };
    f.next().is_none().then_some((path, sort, asc))
}

// ---------------------------------------------------------------------------------------------
// The live child.
// ---------------------------------------------------------------------------------------------

struct Link {
    stdin: ChildStdin,
    pid: u32,
    generation: u64,
    /// `open` lines sent but not yet acknowledged with `ok`.
    pending: VecDeque<String>,
}

static LINK: Mutex<Option<Link>> = Mutex::new(None);
static SPAWNS: AtomicU64 = AtomicU64::new(0);
/// How the most recent viewer ended, for the test driver: 0 running / none, 1 `closed`, 2 EOF
/// without `closed` (crash or kill).
static LAST_END: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// The most recent viewer's pid (0: none yet), for the test driver.
static LAST_PID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Show `path` in the Ferrite Viewer, starting the viewer process if none is running.
/// `sort` / `ascending` order the ← → steps through the file's folder.
/// Background runs record the file for the test driver; with `FERRITE_TEST_NO_VIEWER=1` they
/// only record it and start no viewer.
pub fn open_in_viewer(path: &Path, sort: SortKey, ascending: bool) {
    if super::util::background_mode() {
        super::testdriver::record_view(path);
        if std::env::var_os("FERRITE_TEST_NO_VIEWER").is_some_and(|v| v == "1") {
            return;
        }
    }
    send(encode_open(path, sort, ascending));
}

/// Tell a running viewer to switch appearance ("auto", "light", "dark"). Starts no viewer: a
/// new one reads the setting itself. Not an `open` line, so no `ok` is awaited.
pub fn send_appearance(key: &str) {
    let mut guard = LINK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(link) = guard.as_mut() {
        let _ = link
            .stdin
            .write_all(format!("appearance {key}\n").as_bytes())
            .and_then(|_| link.stdin.flush());
    }
}

fn send(line: String) {
    let mut guard = LINK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(link) = guard.as_mut() {
        if link.stdin.write_all(line.as_bytes()).is_ok() && link.stdin.flush().is_ok() {
            link.pending.push_back(line);
            return;
        }
        // The viewer died before its reader thread noticed. Only this new file goes to the next
        // viewer: one of the unhandled ones may be what crashed it.
        *guard = None;
    }
    let Some(mut link) = spawn() else { return };
    if link.stdin.write_all(line.as_bytes()).is_ok() && link.stdin.flush().is_ok() {
        link.pending.push_back(line);
    }
    *guard = Some(link);
}

fn spawn() -> Option<Link> {
    let exe = std::env::current_exe().ok()?;
    let mut cmd = Command::new(exe);
    cmd.arg("--viewer")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .env_remove("FERRITE_TEST_SCRIPT");
    if let Some(script) = std::env::var_os("FERRITE_VIEWER_TEST_SCRIPT") {
        cmd.env("FERRITE_TEST_SCRIPT", script);
    }
    if let Some(out) = std::env::var_os("FERRITE_VIEWER_TEST_OUT") {
        cmd.env("FERRITE_TEST_OUT", out);
    }
    let mut child = cmd.spawn().ok()?;
    let stdin = child.stdin.take()?;
    let stdout = child.stdout.take()?;
    let generation = SPAWNS.fetch_add(1, Ordering::Relaxed) + 1;
    let pid = child.id();
    LAST_PID.store(pid, Ordering::Relaxed);
    LAST_END.store(0, Ordering::Relaxed);
    std::thread::Builder::new()
        .name("viewer-link".into())
        .spawn(move || {
            let mut clean = false;
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                match parse_out(&line) {
                    Some(Out::Opened) => {
                        if let Some(l) = LINK.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
                            && l.generation == generation
                        {
                            l.pending.pop_front();
                        }
                        // The viewer has just shown the file and asked to come forward; macOS 14
                        // only lets it if the active app (Ferrite) yields.
                        yield_activation(pid);
                    }
                    Some(Out::Reveal(p)) => on_main(move || reveal(p)),
                    Some(Out::Closed) => {
                        clean = true;
                        break;
                    }
                    None => {}
                }
            }
            // `closed` or EOF: forget this child (closing its stdin) and reap it.
            let unsent = {
                let mut g = LINK.lock().unwrap_or_else(|e| e.into_inner());
                match g.as_ref() {
                    Some(l) if l.generation == generation => g.take().map(|l| l.pending),
                    _ => None,
                }
            };
            let _ = child.wait();
            LAST_END.store(if clean { 1 } else { 2 }, Ordering::Relaxed);
            // Files sent while the viewer was closing go to a new one. Not after a crash: the
            // file that crashed it would just crash the next one.
            if clean {
                for line in unsent.into_iter().flatten() {
                    send(line);
                }
            }
        })
        .ok()?;
    Some(Link {
        stdin,
        pid,
        generation,
        pending: VecDeque::new(),
    })
}

fn on_main(f: impl FnOnce() + Send + 'static) {
    dispatch2::DispatchQueue::main().exec_async(f);
}

/// Let the viewer come to the front (macOS 14 cooperative activation).
fn yield_activation(pid: u32) {
    if super::util::background_mode() {
        return;
    }
    on_main(move || {
        let Some(mtm) = objc2_foundation::MainThreadMarker::new() else {
            return;
        };
        if let Some(app) =
            objc2_app_kit::NSRunningApplication::runningApplicationWithProcessIdentifier(pid as i32)
        {
            objc2_app_kit::NSApplication::sharedApplication(mtm).yieldActivationToApplication(&app);
        }
    });
}

/// Show in Ferrite: the front window goes to the file's folder and selects it.
fn reveal(p: PathBuf) {
    let Some(mtm) = objc2_foundation::MainThreadMarker::new() else {
        return;
    };
    let Some(parent) = p.parent().map(Path::to_path_buf) else {
        return;
    };
    let d = super::app_delegate::FerriteAppDelegate::shared(mtm);
    let w = match d.key_window_controller() {
        Some(w) => w,
        None => d.new_window(Some(parent.clone())),
    };
    w.reveal(p);
    if !super::util::background_mode() {
        objc2_app_kit::NSApplication::sharedApplication(mtm).activate();
        w.window().makeKeyAndOrderFront(None);
    }
}

/// Test driver: (pid of the viewer Ferrite is linked to, most recent viewer's pid, viewers
/// started so far).
pub fn test_state() -> (Option<u32>, Option<u32>, u64) {
    let pid = LINK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|l| l.pid);
    let last = LAST_PID.load(Ordering::Relaxed);
    (
        pid,
        (last != 0).then_some(last),
        SPAWNS.load(Ordering::Relaxed),
    )
}

/// Test driver: how the most recent viewer ended ("running", "closed" or "eof").
pub fn test_last_end() -> &'static str {
    match LAST_END.load(Ordering::Relaxed) {
        1 => "closed",
        2 => "eof",
        _ => "running",
    }
}

/// Test driver: Ferrite is linked to a viewer, or the last one hasn't been reaped yet.
pub fn test_live() -> bool {
    let (pid, last, _) = test_state();
    // SAFETY: kill with signal 0 only checks that the process exists.
    pid.is_some() || last.is_some_and(|p| unsafe { libc::kill(p as i32, 0) } == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_line_matches_the_protocol() {
        assert_eq!(
            encode_open(Path::new("/x/a b.md"), SortKey::Name, true),
            "open\t/x/a b.md\tname\tasc\n"
        );
        assert_eq!(
            encode_open(Path::new("/x/y"), SortKey::Modified, false),
            "open\t/x/y\tmodified\tdesc\n"
        );
    }

    #[test]
    fn open_line_round_trips_every_sort() {
        for key in [
            SortKey::Name,
            SortKey::Modified,
            SortKey::Created,
            SortKey::Added,
            SortKey::Size,
            SortKey::Kind,
        ] {
            for asc in [true, false] {
                let p = Path::new("/x/tab\there\\back\nline é.md");
                let line = encode_open(p, key, asc);
                assert_eq!(line.matches('\n').count(), 1, "one line: {line:?}");
                assert_eq!(line.matches('\t').count(), 3, "three separators: {line:?}");
                assert_eq!(
                    parse_open(line.trim_end_matches('\n')),
                    Some((p.to_path_buf(), key, asc))
                );
            }
        }
    }

    #[test]
    fn reveal_round_trips_spaces_and_tabs() {
        assert_eq!(
            parse_out("reveal\t/x/a b.md"),
            Some(Out::Reveal(PathBuf::from("/x/a b.md")))
        );
        let p = Path::new("/x/a\tb\\t.md");
        let line = encode_reveal(p);
        assert_eq!(line, "reveal\t/x/a\\tb\\\\t.md\n");
        assert_eq!(
            parse_out(line.trim_end_matches('\n')),
            Some(Out::Reveal(p.to_path_buf()))
        );
    }

    #[test]
    fn carriage_returns_survive_the_round_trip() {
        // Custom folder icons are files named "Icon\r"; `lines()` would eat a bare \r.
        let p = Path::new("/x/Icon\r");
        let line = encode_reveal(p);
        assert_eq!(line, "reveal\t/x/Icon\\r\n");
        assert_eq!(
            parse_out(line.trim_end_matches('\n')),
            Some(Out::Reveal(p.to_path_buf()))
        );
        let open = encode_open(p, SortKey::Name, true);
        assert_eq!(
            parse_open(open.trim_end_matches('\n')),
            Some((p.to_path_buf(), SortKey::Name, true))
        );
    }

    #[test]
    fn other_output_lines() {
        assert_eq!(parse_out("closed"), Some(Out::Closed));
        assert_eq!(parse_out("ok"), Some(Out::Opened));
        assert_eq!(parse_out("garbage"), None);
        assert_eq!(parse_open("open\t/x\tsideways\tasc"), None);
        assert_eq!(parse_open("open\t/x\tname"), None);
    }
}
