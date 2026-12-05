//! The scanning helper: background priority, capped threads, one build per index at a time.

use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_ferrite-indexer");
const UUID: &str = "00112233445566778899aabbccddeeff";

#[test]
fn background_priority_and_capped_threads() {
    let out = Command::new(BIN)
        .args(["--priority", "background", "--report-priority"])
        .output()
        .unwrap();
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("background 1"), "{s}");
    // Disk I/O at the utility tier, not fully throttled: a refresh must still finish while the
    // Mac is busy (IOPOL_UTILITY = 4).
    assert!(s.contains("io 4"), "{s}");
    let threads: usize = s
        .split_whitespace()
        .skip_while(|w| *w != "threads")
        .nth(1)
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    let ncpu = std::thread::available_parallelism().map_or(8, |n| n.get());
    assert!(threads >= 2 && threads <= ncpu.max(2), "{s}");
    assert!(threads < ncpu || ncpu <= 2, "fewer threads than cores: {s}");
    let out = Command::new(BIN)
        .args(["--priority", "utility", "--report-priority"])
        .output()
        .unwrap();
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("background 0"), "first builds run at utility priority: {s}");
}

#[test]
fn second_build_of_the_same_index_reports_busy() {
    let t = tempfile::TempDir::new().unwrap();
    let root = t.path().join("root");
    std::fs::create_dir_all(root.join("a")).unwrap();
    std::fs::write(root.join("a/x"), b"x").unwrap();
    let out = t.path().join("index.fidx");
    let spawn = || {
        Command::new(BIN)
            .arg(&root)
            .arg(&out)
            .arg(UUID)
            .env("FERRITE_INDEXER_TEST_HOLD_MS", "1500")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let a = spawn();
    std::thread::sleep(std::time::Duration::from_millis(300));
    let b = spawn();
    let oa = String::from_utf8_lossy(&a.wait_with_output().unwrap().stdout).into_owned();
    let ob = String::from_utf8_lossy(&b.wait_with_output().unwrap().stdout).into_owned();
    // Whichever got the lock first builds; the other reports busy (never two builds at once).
    let done = [&oa, &ob].iter().filter(|o| o.contains("done ")).count();
    let busy = [&oa, &ob].iter().filter(|o| o.trim_end().ends_with("busy")).count();
    assert_eq!((done, busy), (1, 1), "a: {oa}\nb: {ob}");
    assert!(out.exists());
}
