//! Dev tool: scan a volume, write the index, then measure what Ferrite will see.
//!   ferrite-index-probe <root> <out.fidx> [hold-seconds]
//! Prints entries, scan time, file size, peak RSS during the scan, cold and warm full-name scan
//! times, then holds (so `footprint -p <pid>` can be taken) before exiting.

use index::{Columns, Header, ScanOptions, ScanProgress, open, scan, write};
use std::path::PathBuf;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

fn peak_rss_mb() -> f64 {
    // SAFETY: getrusage fills a plain struct.
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
    ru.ru_maxrss as f64 / (1024.0 * 1024.0) // bytes on macOS
}

/// Scan every folded name for a needle (the work a query does), single-threaded.
fn full_name_scan(m: &impl Columns, needle: &[u8]) -> (usize, f64) {
    let t = Instant::now();
    let mut hits = 0;
    for i in 0..m.len() {
        if m.folded(i).windows(needle.len()).any(|w| w == needle) {
            hits += 1;
        }
    }
    (hits, t.elapsed().as_secs_f64() * 1000.0)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let root = PathBuf::from(args.get(1).map(String::as_str).unwrap_or("/"));
    let out = PathBuf::from(
        args.get(2)
            .map(String::as_str)
            .unwrap_or("/tmp/ferrite-probe.fidx"),
    );
    let hold: u64 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(20);

    // `--open-only`: skip the scan; measure a fresh process that just maps and searches the file.
    if args.iter().any(|a| a == "--open-only") {
        let m = open(&out, [0; 16]).expect("open");
        let (_, cold) = full_name_scan(&m, b"zzqxjw");
        let (_, warm) = full_name_scan(&m, b"zzqxjw");
        let packages = (0..m.len()).filter(|&i| m.flags(i).is_package()).count();
        if args.iter().any(|a| a == "--list-packages") {
            for i in (0..m.len()).filter(|&i| m.flags(i).is_package()) {
                println!("{}", index::path_of(&m, i).display());
            }
            return;
        }
        println!(
            "open-only: {} entries, {packages} packages, cold {cold:.0} ms, warm {warm:.0} ms",
            m.len()
        );
        println!("READY pid {}", std::process::id());
        std::thread::sleep(std::time::Duration::from_secs(hold));
        return;
    }
    let opts = ScanOptions::for_volume(&root);
    let progress = ScanProgress::default();
    let (data, stats) = scan(&opts, &progress).expect("scan");
    println!("entries: {}", stats.entries);
    println!("denied folders: {}", stats.denied);
    println!("scan time: {:.1} s", stats.elapsed.as_secs_f64());
    let t = Instant::now();
    let created = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let header = Header {
        volume_uuid: [0; 16],
        last_event_id: 0,
        created_unix: created,
        root: root.clone(),
    };
    write(&data, &header, &out).expect("write");
    println!("write time: {:.1} s", t.elapsed().as_secs_f64());
    println!("peak RSS during scan+write: {:.0} MB", peak_rss_mb());
    drop(data);

    let m = open(&out, [0; 16]).expect("open");
    println!("index file: {:.0} MB", m.file_len() as f64 / 1e6);
    let (_, cold) = full_name_scan(&m, b"zzqxjw");
    let (_, warm) = full_name_scan(&m, b"zzqxjw");
    let (hits, warm2) = full_name_scan(&m, b"invoice");
    println!(
        "full-name scan, single thread: cold {cold:.0} ms, warm {warm:.0} ms (\"invoice\": {hits} hits, {warm2:.0} ms)"
    );
    println!("READY pid {}", std::process::id());
    std::thread::sleep(std::time::Duration::from_secs(hold));
}
