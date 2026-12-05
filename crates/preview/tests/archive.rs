use preview::{ArchiveFormat, Cancel, Error, archive::list_archive};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, atomic::AtomicBool};
use std::time::{Duration, Instant};

/// Counts live and peak heap bytes per thread, so a test can assert that a crafted archive
/// was listed without a large allocation.
struct Tracking;

thread_local! {
    static LIVE: Cell<usize> = const { Cell::new(0) };
    static PEAK: Cell<usize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for Tracking {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let _ = LIVE.try_with(|c| {
            let n = c.get() + l.size();
            c.set(n);
            let _ = PEAK.try_with(|p| p.set(p.get().max(n)));
        });
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, l: Layout) {
        let _ = LIVE.try_with(|c| c.set(c.get().saturating_sub(l.size())));
        unsafe { System.dealloc(ptr, l) }
    }
}

#[global_allocator]
static ALLOC: Tracking = Tracking;

/// Peak bytes allocated on this thread while `f` runs, above what was live before.
fn peak_during<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let base = LIVE.with(Cell::get);
    PEAK.with(|p| p.set(base));
    let out = f();
    (out, PEAK.with(Cell::get) - base)
}

fn cancel() -> Cancel {
    Arc::new(AtomicBool::new(false))
}

fn zip_bytes(n_files: usize) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default();
    for i in 0..n_files {
        w.start_file(format!("f{i}.txt"), opts).unwrap();
        w.write_all(b"hello").unwrap();
    }
    w.finish().unwrap().into_inner()
}

fn write(dir: &Path, name: &str, data: &[u8]) -> std::path::PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, data).unwrap();
    p
}

#[test]
fn zip_lists_entries() {
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default();
    w.start_file("a.txt", opts).unwrap();
    w.write_all(b"hello").unwrap();
    w.add_directory("d/", opts).unwrap();
    let data = w.finish().unwrap().into_inner();
    let dir = tempfile::tempdir().unwrap();
    let p = write(dir.path(), "x.zip", &data);
    let l = list_archive(&p, ArchiveFormat::Zip, 100, u64::MAX, &cancel()).unwrap();
    assert_eq!(l.entries.len(), 2);
    assert_eq!(l.entries[0].path, "a.txt");
    assert_eq!(l.entries[0].size, 5);
    assert!(!l.entries[0].is_dir);
    assert!(l.entries[1].is_dir);
    assert!(l.entries[0].modified.is_some());
    assert_eq!(l.total_size, 5);
    assert!(!l.truncated);
}

#[test]
fn tar_gz_lists_entries() {
    let mut tb = tar::Builder::new(Vec::new());
    let mut h = tar::Header::new_gnu();
    h.set_size(5);
    h.set_mode(0o644);
    h.set_cksum();
    tb.append_data(&mut h, "a.txt", &b"hello"[..]).unwrap();
    let mut h = tar::Header::new_gnu();
    h.set_entry_type(tar::EntryType::Directory);
    h.set_size(0);
    h.set_mode(0o755);
    h.set_cksum();
    tb.append_data(&mut h, "d/", &b""[..]).unwrap();
    let tar_bytes = tb.into_inner().unwrap();
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(&tar_bytes).unwrap();
    let gz = enc.finish().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let pg = write(dir.path(), "x.tar.gz", &gz);
    let pt = write(dir.path(), "x.tar", &tar_bytes);
    for (p, f) in [(pg, ArchiveFormat::TarGz), (pt, ArchiveFormat::Tar)] {
        let l = list_archive(&p, f, 100, u64::MAX, &cancel()).unwrap();
        assert_eq!(l.entries.len(), 2);
        assert_eq!(l.entries[0].path, "a.txt");
        assert_eq!(l.entries[0].size, 5);
        assert!(!l.entries[0].is_dir);
        assert!(l.entries[1].is_dir);
        assert_eq!(l.total_size, 5);
    }
}

#[test]
fn entry_cap() {
    let dir = tempfile::tempdir().unwrap();
    let p = write(dir.path(), "x.zip", &zip_bytes(150));
    let l = list_archive(&p, ArchiveFormat::Zip, 100, u64::MAX, &cancel()).unwrap();
    assert_eq!(l.entries.len(), 100);
    assert!(l.truncated);
}

#[test]
fn cancelled_returns_error() {
    let dir = tempfile::tempdir().unwrap();
    let p = write(dir.path(), "x.zip", &zip_bytes(10));
    let c = cancel();
    c.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(matches!(
        list_archive(&p, ArchiveFormat::Zip, 100, u64::MAX, &c),
        Err(Error::Cancelled)
    ));
}

#[test]
fn truncated_zip_is_error_not_panic() {
    let data = zip_bytes(5);
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("t.zip");
    let mut n = 0;
    while n < data.len() {
        std::fs::write(&p, &data[..n]).unwrap();
        let _ = list_archive(&p, ArchiveFormat::Zip, 100, u64::MAX, &cancel());
        n += 7;
    }
}

#[test]
fn truncated_tar_gz_is_error_not_panic() {
    let mut tb = tar::Builder::new(Vec::new());
    let mut h = tar::Header::new_gnu();
    h.set_size(5);
    h.set_mode(0o644);
    h.set_cksum();
    tb.append_data(&mut h, "a.txt", &b"hello"[..]).unwrap();
    let tar_bytes = tb.into_inner().unwrap();
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(&tar_bytes).unwrap();
    let data = enc.finish().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("t.tgz");
    for n in 0..data.len() {
        std::fs::write(&p, &data[..n]).unwrap();
        let _ = list_archive(&p, ArchiveFormat::TarGz, 100, u64::MAX, &cancel());
    }
}


/// A raw 512-byte tar header with a valid checksum.
fn raw_header(name: &str, size: u64, kind: u8) -> [u8; 512] {
    let mut h = [0u8; 512];
    h[..name.len()].copy_from_slice(name.as_bytes());
    h[100..108].copy_from_slice(b"0000644\0");
    let sz = format!("{size:011o}\0");
    h[124..136].copy_from_slice(sz.as_bytes());
    h[136..148].copy_from_slice(b"00000000000\0");
    h[156] = kind;
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    h[148..156].copy_from_slice(b"        ");
    let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
    h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    h
}

fn gz(data: &[u8]) -> Vec<u8> {
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    enc.write_all(data).unwrap();
    enc.finish().unwrap()
}

/// A gzip stream (concatenated members) of `header`, then `mib` MiB of zeros, then `tail`.
fn gz_with_zeros(header: &[u8], mib: usize, tail: &[u8]) -> Vec<u8> {
    let zeros = gz(&vec![0u8; 1 << 20]);
    let mut out = gz(header);
    for _ in 0..mib {
        out.extend_from_slice(&zeros);
    }
    out.extend_from_slice(&gz(tail));
    out
}

#[test]
fn tar_gz_long_name_record_is_bounded() {
    // A GNU long-name record claiming 64 MiB: the old reader read it whole into memory.
    let header = raw_header("././@LongLink", 64 << 20, b'L');
    let mut tail = raw_header("after.txt", 0, b'0').to_vec();
    tail.extend_from_slice(&[0u8; 1024]);
    let data = gz_with_zeros(&header, 64, &tail);
    let dir = tempfile::tempdir().unwrap();
    let p = write(dir.path(), "x.tar.gz", &data);
    let (r, peak) = peak_during(|| list_archive(&p, ArchiveFormat::TarGz, 100, 1 << 30, &cancel()));
    assert!(matches!(r, Err(Error::Malformed(_))), "{r:?}");
    assert!(peak < 8 << 20, "peak {peak}");
}

#[test]
fn tar_pax_record_is_bounded() {
    let header = raw_header("PaxHeaders/x", 64 << 20, b'x');
    let mut data = header.to_vec();
    data.resize(512 + (64 << 20) + 512, 0);
    let dir = tempfile::tempdir().unwrap();
    let p = write(dir.path(), "x.tar", &data);
    let (r, peak) = peak_during(|| list_archive(&p, ArchiveFormat::Tar, 100, 1 << 30, &cancel()));
    assert!(matches!(r, Err(Error::Malformed(_))), "{r:?}");
    assert!(peak < 8 << 20, "peak {peak}");
}

#[test]
fn tar_long_name_and_pax_path_apply() {
    let long = "d/".repeat(80) + "file.txt";
    let mut data = Vec::new();
    let mut name = long.clone().into_bytes();
    name.push(0);
    data.extend_from_slice(&raw_header("././@LongLink", name.len() as u64, b'L'));
    name.resize(name.len().div_ceil(512) * 512, 0);
    data.extend_from_slice(&name);
    data.extend_from_slice(&raw_header("truncated", 3, b'0'));
    data.extend_from_slice(&[b'a'; 512]);
    let rec = "path=pax/name.txt\n";
    let rec = format!("{} {rec}", rec.len() + 3);
    data.extend_from_slice(&raw_header("PaxHeaders/x", rec.len() as u64, b'x'));
    let mut r = rec.into_bytes();
    r.resize(512, 0);
    data.extend_from_slice(&r);
    data.extend_from_slice(&raw_header("short", 0, b'0'));
    data.extend_from_slice(&[0u8; 1024]);
    let dir = tempfile::tempdir().unwrap();
    let p = write(dir.path(), "x.tar", &data);
    let l = list_archive(&p, ArchiveFormat::Tar, 100, u64::MAX, &cancel()).unwrap();
    let names: Vec<_> = l.entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(names, [long.as_str(), "pax/name.txt"]);
    assert_eq!(l.entries[0].size, 3);
}

#[test]
fn plain_tar_skips_entry_data_by_seeking() {
    // One 4 GiB entry (a sparse file: no disk used), then a second entry. With a 1 MiB read
    // budget the second is only reachable if the first entry's data is seeked over.
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("big.tar");
    let big: u64 = 4 << 30;
    {
        let mut f = std::fs::File::create(&p).unwrap();
        f.write_all(&raw_header("big.bin", big, b'0')).unwrap();
        use std::io::{Seek, SeekFrom};
        f.seek(SeekFrom::Start(512 + big)).unwrap();
        f.write_all(&raw_header("next.txt", 0, b'0')).unwrap();
        f.write_all(&[0u8; 1024]).unwrap();
    }
    let t = Instant::now();
    let l = list_archive(&p, ArchiveFormat::Tar, 100, 1 << 20, &cancel()).unwrap();
    assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
    assert_eq!(l.entries.len(), 2);
    assert_eq!(l.entries[0].size, big);
    assert_eq!(l.entries[1].path, "next.txt");
}

#[test]
fn tar_gz_stops_at_byte_budget() {
    let header = raw_header("zeros.bin", 64 << 20, b'0');
    let mut tail = raw_header("after.txt", 0, b'0').to_vec();
    tail.extend_from_slice(&[0u8; 1024]);
    let data = gz_with_zeros(&header, 64, &tail);
    let dir = tempfile::tempdir().unwrap();
    let p = write(dir.path(), "x.tar.gz", &data);
    let l = list_archive(&p, ArchiveFormat::TarGz, 100, 4 << 20, &cancel()).unwrap();
    assert!(l.truncated);
    assert_eq!(l.entries.len(), 1);
    assert_eq!(l.entries[0].path, "zeros.bin");
}

#[test]
fn tar_gz_cancel_inside_large_entry() {
    let header = raw_header("zeros.bin", 1 << 30, b'0');
    let mut tail = raw_header("after.txt", 0, b'0').to_vec();
    tail.extend_from_slice(&[0u8; 1024]);
    let data = gz_with_zeros(&header, 1024, &tail);
    let dir = tempfile::tempdir().unwrap();
    let p = write(dir.path(), "x.tar.gz", &data);
    let c = cancel();
    let c2 = c.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(30));
        c2.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    let r = list_archive(&p, ArchiveFormat::TarGz, 100, u64::MAX, &c);
    assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
}
