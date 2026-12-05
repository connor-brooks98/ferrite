//! Ferrite's scanning helper. Runs as its own process so the scan's large, short-lived heap goes
//! back to macOS when it exits; the app only maps the finished file.
//!   ferrite-indexer [--priority background|utility] <root> <out.fidx> <volume-uuid-hex32>
//!   ferrite-indexer --priority <p> --report-priority   (apply the policy, print it, exit)
//! Prints `entries <n>` about twice a second, then `done <entries>` (or `error <msg>`), or just
//! `busy` if another build of the same index file is already running.
//!
//! It never hogs the Mac: background priority (efficiency cores, throttled I/O) for refreshes,
//! utility only for a very first build, and a capped thread pool either way. It stops if Ferrite
//! goes away.

use index::{Header, ScanOptions, ScanProgress, current_event_id, scan, write};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn parse_uuid(s: &str) -> Option<[u8; 16]> {
    if s.len() != 32 {
        return None;
    }
    let bytes: Vec<u8> = (0..32)
        .step_by(2)
        .filter_map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect();
    bytes.try_into().ok()
}

/// Cores of the efficiency cluster (`hw.perflevel1.physicalcpu`), if the Mac has one.
fn efficiency_cores() -> Option<usize> {
    let mut v: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>();
    // SAFETY: valid name, output buffer and length.
    let r = unsafe {
        libc::sysctlbyname(
            c"hw.perflevel1.physicalcpu".as_ptr(),
            (&raw mut v).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (r == 0 && v > 0).then_some(v as usize)
}

unsafe extern "C" {
    fn setiopolicy_np(iotype: libc::c_int, scope: libc::c_int, policy: libc::c_int) -> libc::c_int;
    fn getiopolicy_np(iotype: libc::c_int, scope: libc::c_int) -> libc::c_int;
}
const IOPOL_TYPE_DISK: libc::c_int = 0;
const IOPOL_SCOPE_PROCESS: libc::c_int = 0;
const IOPOL_UTILITY: libc::c_int = 4;

/// Apply the priority policy; returns the number of scan threads.
fn apply_priority(background: bool) -> usize {
    let ncpu = std::thread::available_parallelism().map_or(4, |n| n.get());
    let threads = if background {
        // SAFETY: plain syscall on this process.
        unsafe { libc::setpriority(libc::PRIO_DARWIN_PROCESS, 0, libc::PRIO_DARWIN_BG) };
        // Background priority also puts disk I/O in the fully throttled tier, where a scan can
        // stall for minutes whenever anything else touches the disk. The utility tier still
        // yields to foreground I/O but keeps making progress.
        // SAFETY: plain syscall on this process.
        unsafe { setiopolicy_np(IOPOL_TYPE_DISK, IOPOL_SCOPE_PROCESS, IOPOL_UTILITY) };
        efficiency_cores().unwrap_or(ncpu / 4).max(2)
    } else {
        // SAFETY: plain syscall on this process (a little below normal).
        unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 5) };
        (ncpu / 2).max(2)
    };
    let threads = threads.min(ncpu.max(2));
    let _ = rayon::ThreadPoolBuilder::new().num_threads(threads).build_global();
    threads
}

fn is_background() -> bool {
    // SAFETY: plain query on this process.
    unsafe { libc::getpriority(libc::PRIO_DARWIN_PROCESS, 0) != 0 }
}

/// Exclusive lock on `<out>.lock` for the whole build (None: another build holds it).
fn lock_build(out: &std::path::Path) -> Option<std::fs::File> {
    use std::os::fd::AsRawFd;
    let mut name = out.as_os_str().to_owned();
    name.push(".lock");
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(PathBuf::from(name))
        .ok()?;
    // SAFETY: valid descriptor; the lock lasts as long as the file stays open.
    (unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0).then_some(f)
}

fn main() {
    let mut a: Vec<String> = std::env::args().collect();
    let mut background = true;
    if let Some(i) = a.iter().position(|x| x == "--priority") {
        background = a.get(i + 1).map(String::as_str) != Some("utility");
        a.drain(i..(i + 2).min(a.len()));
    }
    let threads = apply_priority(background);
    if a.iter().any(|x| x == "--report-priority") {
        // SAFETY: plain query on this process.
        let io = unsafe { getiopolicy_np(IOPOL_TYPE_DISK, IOPOL_SCOPE_PROCESS) };
        println!("background {} threads {threads} io {io}", u8::from(is_background()));
        return;
    }
    let (Some(root), Some(out), Some(uuid)) =
        (a.get(1), a.get(2), a.get(3).and_then(|u| parse_uuid(u)))
    else {
        println!("error usage: ferrite-indexer [--priority background|utility] <root> <out.fidx> <uuid-hex32>");
        std::process::exit(2);
    };
    let Some(_lock) = lock_build(std::path::Path::new(out)) else {
        println!("busy");
        return;
    };
    // If Ferrite quits or crashes, stop: nobody would use the result.
    std::thread::spawn(|| {
        loop {
            // SAFETY: plain query.
            if unsafe { libc::getppid() } == 1 {
                std::process::exit(3);
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
    if let Some(ms) = std::env::var("FERRITE_INDEXER_TEST_HOLD_MS")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        std::thread::sleep(Duration::from_millis(ms));
    }
    let root = PathBuf::from(root);
    // Events from this moment on are replayed by the app, so nothing changed during the scan is lost.
    let since = current_event_id();
    let progress = Arc::new(ScanProgress::default());
    let p2 = progress.clone();
    std::thread::spawn(move || {
        loop {
            println!("entries {}", p2.entries.load(Ordering::Relaxed));
            let _ = std::io::stdout().flush();
            std::thread::sleep(Duration::from_millis(500));
        }
    });
    let opts = ScanOptions::for_volume(&root);
    match scan(&opts, &progress) {
        Ok((data, stats)) => {
            let created = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let header = Header {
                volume_uuid: uuid,
                last_event_id: since,
                created_unix: created,
                root,
            };
            match write(&data, &header, &PathBuf::from(out)) {
                Ok(()) => println!("done {}", stats.entries),
                Err(e) => println!("error {e}"),
            }
        }
        Err(e) => println!("error {e:?}"),
    }
    let _ = std::io::stdout().flush();
}
