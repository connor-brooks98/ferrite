//! Read-only archive listings. Nothing is ever extracted or written.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::{ArchiveFormat, Cancel, Error};

/// How many entries to read between cancellation checks.
const CANCEL_EVERY: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveEntry {
    pub path: String,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub is_dir: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    pub entries: Vec<ArchiveEntry>,
    /// Sum of the uncompressed sizes of the entries in `entries` (only the listed ones when
    /// `truncated`).
    pub total_size: u64,
    pub truncated: bool,
}

/// List up to `max_entries` entries of an archive without extracting anything. Checks `cancel`
/// periodically and returns `Err(Cancelled)` when it is set. A tar stream is read for at most
/// `max_bytes` (entry data of a plain `.tar` is seeked over, not read); past that the listing
/// so far is returned with `truncated` set.
pub fn list_archive(
    path: &Path,
    fmt: ArchiveFormat,
    max_entries: usize,
    max_bytes: u64,
    cancel: &Cancel,
) -> Result<Listing, Error> {
    let file = File::open(path)?;
    match fmt {
        ArchiveFormat::Zip => list_zip(file, max_entries, cancel),
        ArchiveFormat::Tar => list_tar(BufReader::new(file), max_entries, max_bytes, cancel),
        ArchiveFormat::TarGz => list_tar(
            flate2::read::MultiGzDecoder::new(BufReader::new(file)),
            max_entries,
            max_bytes,
            cancel,
        ),
    }
}

fn unix_time(secs: u64) -> Option<SystemTime> {
    UNIX_EPOCH.checked_add(Duration::from_secs(secs))
}

fn list_zip(file: File, max: usize, cancel: &Cancel) -> Result<Listing, Error> {
    let mut zip = zip::ZipArchive::new(BufReader::new(file)).map_err(zip_err)?;
    let mut out = Listing {
        entries: Vec::new(),
        total_size: 0,
        truncated: false,
    };
    for i in 0..zip.len() {
        if out.entries.len() >= max {
            out.truncated = true;
            break;
        }
        if i.is_multiple_of(CANCEL_EVERY) && cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let f = zip.by_index_raw(i).map_err(zip_err)?;
        let modified = f.last_modified().and_then(dos_time);
        out.total_size = out.total_size.saturating_add(f.size());
        out.entries.push(ArchiveEntry {
            path: String::from_utf8_lossy(f.name_raw()).into_owned(),
            size: f.size(),
            modified,
            is_dir: f.is_dir(),
        });
    }
    Ok(out)
}

/// DOS (local, zone-less) timestamp -> SystemTime, treating the fields as UTC.
fn dos_time(dt: zip::DateTime) -> Option<SystemTime> {
    let (y, m, d) = (
        i64::from(dt.year()),
        i64::from(dt.month()),
        i64::from(dt.day()),
    );
    // Days from civil (Howard Hinnant).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400
        + i64::from(dt.hour()) * 3600
        + i64::from(dt.minute()) * 60
        + i64::from(dt.second());
    unix_time(u64::try_from(secs).ok()?)
}

fn zip_err(e: zip::result::ZipError) -> Error {
    match e {
        zip::result::ZipError::Io(e) => Error::Io(e),
        e => Error::Malformed(e.to_string()),
    }
}

/// Name and PAX records (`L`, `K`, `x`, `g`) larger than this are refused as malformed.
const MAX_META_RECORD: u64 = 1 << 20;
/// Chunk size, and so the cancellation granularity, when entry data must be read to skip it.
const SKIP_CHUNK: usize = 64 << 10;

/// A tar byte source that can skip entry data cheaply when it is seekable.
trait TarSource: Read {
    /// Skip `n` bytes without reading them. `Ok(false)` means the source can't, and the
    /// caller must read and discard them.
    fn seek_skip(&mut self, n: u64) -> std::io::Result<bool>;
}

impl TarSource for BufReader<File> {
    fn seek_skip(&mut self, n: u64) -> std::io::Result<bool> {
        let n = i64::try_from(n).map_err(|_| std::io::Error::other("entry too large"))?;
        self.seek_relative(n)?;
        Ok(true)
    }
}

impl<R: Read> TarSource for flate2::read::MultiGzDecoder<R> {
    fn seek_skip(&mut self, _: u64) -> std::io::Result<bool> {
        Ok(false)
    }
}

/// Why the walk stopped early without an error.
enum Stop {
    Budget,
    Eof,
}

/// Every read the walk makes goes through here: it enforces the byte budget and checks
/// `cancel` per chunk.
struct Walker<'a, S> {
    src: S,
    read: u64,
    budget: u64,
    cancel: &'a Cancel,
}

impl<S: TarSource> Walker<'_, S> {
    fn check(&self, n: u64) -> Result<Option<Stop>, Error> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        Ok((self.read.saturating_add(n) > self.budget).then_some(Stop::Budget))
    }

    /// Fill `buf` completely. `Ok(Some(Eof))` when the stream ends before the first byte.
    fn fill(&mut self, buf: &mut [u8]) -> Result<Option<Stop>, Error> {
        if let Some(stop) = self.check(buf.len() as u64)? {
            return Ok(Some(stop));
        }
        let mut got = 0;
        while got < buf.len() {
            match self.src.read(&mut buf[got..]) {
                Ok(0) if got == 0 => return Ok(Some(Stop::Eof)),
                Ok(0) => return Err(Error::Malformed("truncated tar".into())),
                Ok(n) => got += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e.into()),
            }
        }
        self.read += buf.len() as u64;
        Ok(None)
    }

    /// Skip `n` bytes of entry data: by seeking when possible, otherwise by reading in
    /// chunks against the budget.
    fn skip(&mut self, mut n: u64) -> Result<Option<Stop>, Error> {
        if n == 0 {
            return Ok(None);
        }
        if self.src.seek_skip(n)? {
            return Ok(None);
        }
        let mut buf = vec![0u8; SKIP_CHUNK];
        while n > 0 {
            let k = n.min(SKIP_CHUNK as u64) as usize;
            match self.fill(&mut buf[..k])? {
                None => n -= k as u64,
                Some(Stop::Eof) => return Err(Error::Malformed("truncated tar".into())),
                Some(stop) => return Ok(Some(stop)),
            }
        }
        Ok(None)
    }
}

/// Bytes up to the first NUL, lossily decoded.
fn field_str(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).into_owned()
}

/// A numeric header field: octal text (spaces and NULs around it ignored), or GNU base-256
/// when the high bit of the first byte is set.
fn field_num(b: &[u8]) -> Option<u64> {
    if b.first().is_some_and(|&c| c & 0x80 != 0) {
        let mut v: u64 = u64::from(b[0] & 0x7F);
        for &c in &b[1..] {
            v = v.checked_mul(256)?.checked_add(u64::from(c))?;
        }
        return Some(v);
    }
    let t = std::str::from_utf8(b).ok()?;
    let t = t.trim_matches(|c: char| c == ' ' || c == '\0');
    if t.is_empty() {
        return Some(0);
    }
    u64::from_str_radix(t, 8).ok()
}

fn checksum_ok(h: &[u8; 512]) -> bool {
    let Some(stored) = field_num(&h[148..156]) else {
        return false;
    };
    let (mut unsigned, mut signed) = (0u64, 0i64);
    for (i, &b) in h.iter().enumerate() {
        let b = if (148..156).contains(&i) { b' ' } else { b };
        unsigned += u64::from(b);
        signed += i64::from(b as i8);
    }
    stored == unsigned || i64::try_from(stored).is_ok_and(|s| s == signed)
}

/// PAX extended header records (`"<len> <key>=<value>\n"`): path, size and mtime.
#[derive(Default)]
struct Pax {
    path: Option<String>,
    size: Option<u64>,
    mtime: Option<u64>,
}

fn parse_pax(mut d: &[u8]) -> Pax {
    let mut pax = Pax::default();
    while !d.is_empty() {
        let Some(sp) = d.iter().position(|&c| c == b' ') else {
            break;
        };
        let Some(len) = std::str::from_utf8(&d[..sp])
            .ok()
            .and_then(|t| t.parse::<usize>().ok())
        else {
            break;
        };
        if len <= sp + 1 || len > d.len() {
            break;
        }
        let rec = &d[sp + 1..len];
        let rec = rec.strip_suffix(b"\n").unwrap_or(rec);
        if let Some(eq) = rec.iter().position(|&c| c == b'=') {
            let (k, v) = (&rec[..eq], &rec[eq + 1..]);
            let v = String::from_utf8_lossy(v);
            match k {
                b"path" => pax.path = Some(v.into_owned()),
                b"size" => pax.size = v.parse().ok(),
                b"mtime" => pax.mtime = v.split('.').next().and_then(|s| s.parse().ok()),
                _ => {}
            }
        }
        d = &d[len..];
    }
    pax
}

fn padded(size: u64) -> Result<u64, Error> {
    size.checked_next_multiple_of(512)
        .ok_or_else(|| Error::Malformed("entry size overflows".into()))
}

/// Walk 512-byte tar headers (v7, ustar, GNU, PAX), never holding more than one
/// `MAX_META_RECORD` in memory and reading at most `budget` bytes. Entry data is seeked over
/// when the source allows it. Stops with `truncated` at `max` entries or at the budget.
fn list_tar<S: TarSource>(
    src: S,
    max: usize,
    budget: u64,
    cancel: &Cancel,
) -> Result<Listing, Error> {
    let mut w = Walker {
        src,
        read: 0,
        budget,
        cancel,
    };
    let mut out = Listing {
        entries: Vec::new(),
        total_size: 0,
        truncated: false,
    };
    let mut long_name: Option<String> = None;
    let mut pax = Pax::default();
    let mut h = [0u8; 512];
    loop {
        match w.fill(&mut h)? {
            None => {}
            Some(Stop::Eof) => break,
            Some(Stop::Budget) => {
                out.truncated = true;
                break;
            }
        }
        if h.iter().all(|&b| b == 0) {
            break;
        }
        if !checksum_ok(&h) {
            return Err(Error::Malformed("bad tar header checksum".into()));
        }
        let kind = h[156];
        let size =
            field_num(&h[124..136]).ok_or_else(|| Error::Malformed("bad tar size field".into()))?;
        if matches!(kind, b'L' | b'K' | b'x' | b'g') {
            if size > MAX_META_RECORD {
                return Err(Error::Malformed("tar name record too large".into()));
            }
            let mut data = vec![0u8; size as usize];
            match w.fill(&mut data)? {
                None => {}
                Some(Stop::Eof) => return Err(Error::Malformed("truncated tar".into())),
                Some(Stop::Budget) => {
                    out.truncated = true;
                    break;
                }
            }
            if w.skip(padded(size)? - size)?.is_some() {
                out.truncated = true;
                break;
            }
            match kind {
                b'L' => long_name = Some(field_str(&data)),
                b'x' => pax = parse_pax(&data),
                _ => {}
            }
            continue;
        }
        if out.entries.len() >= max {
            out.truncated = true;
            break;
        }
        // GNU sparse files carry extra 512-byte maps after the header.
        if kind == b'S' && h[482] != 0 {
            let mut ext = [0u8; 512];
            loop {
                match w.fill(&mut ext)? {
                    None => {}
                    Some(Stop::Eof) => return Err(Error::Malformed("truncated tar".into())),
                    Some(Stop::Budget) => {
                        out.truncated = true;
                        return Ok(out);
                    }
                }
                if ext[504] == 0 {
                    break;
                }
            }
        }
        let posix = &h[257..263] == b"ustar\0";
        let mut path = field_str(&h[..100]);
        if posix && h[345] != 0 {
            path = format!("{}/{path}", field_str(&h[345..500]));
        }
        let path = pax.path.take().or(long_name.take()).unwrap_or(path);
        let stored = pax.size.take().unwrap_or(size);
        let modified = pax
            .mtime
            .take()
            .or_else(|| field_num(&h[136..148]))
            .and_then(unix_time);
        let shown = if kind == b'S' {
            field_num(&h[483..495]).unwrap_or(stored)
        } else {
            stored
        };
        let is_dir = kind == b'5' || (matches!(kind, b'0' | 0) && path.ends_with('/'));
        let has_data = !matches!(kind, b'1' | b'2' | b'3' | b'4' | b'5' | b'6');
        out.total_size = out.total_size.saturating_add(shown);
        out.entries.push(ArchiveEntry {
            path,
            size: shown,
            modified,
            is_dir,
        });
        if has_data && w.skip(padded(stored)?)?.is_some() {
            out.truncated = true;
            break;
        }
    }
    Ok(out)
}
