//! Directory reading with `getattrlistbulk(2)`: one system call returns names and metadata
//! for many entries at once, which is much faster than `readdir` + `lstat` per entry.
//! The M2 whole-disk scanner reuses this.

use crate::entry::{Entry, EntryFlags};
use crate::error::FsError;
use crate::kind::{PACKAGE_EXTENSIONS, extension, kind_for};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CString, OsStr};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const BUF_SIZE: usize = 256 * 1024;

const COMMON: u32 = libc::ATTR_CMN_RETURNED_ATTRS
    | ATTR_CMN_ERROR
    | libc::ATTR_CMN_NAME
    | libc::ATTR_CMN_DEVID
    | libc::ATTR_CMN_OBJTYPE
    | libc::ATTR_CMN_CRTIME
    | libc::ATTR_CMN_MODTIME
    | libc::ATTR_CMN_FNDRINFO
    | libc::ATTR_CMN_FLAGS
    | libc::ATTR_CMN_FILEID
    | libc::ATTR_CMN_ADDEDTIME;
const FILE: u32 = libc::ATTR_FILE_ALLOCSIZE | libc::ATTR_FILE_DATALENGTH;

/// Not exported by the libc crate; value from <sys/attr.h>.
const ATTR_CMN_ERROR: u32 = 0x2000_0000;
const VREG: u32 = 1;
const VDIR: u32 = 2;
const VLNK: u32 = 5;
const SF_DATALESS: u32 = 0x4000_0000;
/// kHasBundle in the Finder flags (big-endian u16 at byte 8 of the Finder info).
const HAS_BUNDLE: u16 = 0x2000;

thread_local! {
    /// One reply buffer per thread, reused for every folder (no fresh 256 KB per directory).
    /// Kept for the thread's life: in the app at most ~16 MB over the rayon and GCD workers.
    static BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Read every direct child of `dir`, including hidden ones.
pub fn read_dir_bulk(dir: &Path) -> Result<Vec<Entry>, FsError> {
    let cpath = CString::new(dir.as_os_str().as_bytes())
        .map_err(|_| FsError::InvalidName(dir.display().to_string()))?;
    // SAFETY: valid NUL-terminated path; fd is closed by the guard below.
    let fd = unsafe {
        libc::open(
            cpath.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(FsError::from_io(io::Error::last_os_error(), dir));
    }
    struct Fd(i32);
    impl Drop for Fd {
        fn drop(&mut self) {
            // SAFETY: we own this descriptor.
            unsafe { libc::close(self.0) };
        }
    }
    let fd = Fd(fd);

    // SAFETY: attrlist is a plain C struct; all-zero is a valid starting value.
    let mut attrs: libc::attrlist = unsafe { std::mem::zeroed() };
    attrs.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
    attrs.commonattr = COMMON;
    attrs.fileattr = FILE;

    BUF.with(|cell| match cell.try_borrow_mut() {
        Ok(mut buf) => read_all(fd.0, &mut attrs, &mut buf, dir),
        Err(_) => read_all(fd.0, &mut attrs, &mut Vec::new(), dir),
    })
}

fn read_all(
    fd: i32,
    attrs: &mut libc::attrlist,
    buf: &mut Vec<u8>,
    dir: &Path,
) -> Result<Vec<Entry>, FsError> {
    if buf.len() < BUF_SIZE {
        buf.resize(BUF_SIZE, 0);
    }
    let mut out = Vec::new();
    loop {
        // SAFETY: buf is valid for BUF_SIZE bytes; attrs is a valid attrlist.
        let n = unsafe {
            libc::getattrlistbulk(
                fd,
                (attrs as *mut libc::attrlist).cast(),
                buf.as_mut_ptr().cast(),
                BUF_SIZE,
                libc::FSOPT_PACK_INVAL_ATTRS as u64,
            )
        };
        if n < 0 {
            return Err(FsError::from_io(io::Error::last_os_error(), dir));
        }
        if n == 0 {
            break;
        }
        let mut off = 0usize;
        for _ in 0..n {
            let len = rd_u32(buf, off) as usize;
            if let Some(e) = parse_record(&buf[off..off + len], dir) {
                out.push(e);
            }
            off += len;
        }
    }
    Ok(out)
}

fn rd_u32(b: &[u8], at: usize) -> u32 {
    u32::from_ne_bytes(b[at..at + 4].try_into().unwrap())
}
fn rd_i32(b: &[u8], at: usize) -> i32 {
    i32::from_ne_bytes(b[at..at + 4].try_into().unwrap())
}
fn rd_u64(b: &[u8], at: usize) -> u64 {
    u64::from_ne_bytes(b[at..at + 8].try_into().unwrap())
}
fn rd_time(b: &[u8], at: usize) -> SystemTime {
    let secs = rd_u64(b, at) as i64;
    let nanos = rd_u64(b, at + 8) as u32;
    if secs >= 0 {
        UNIX_EPOCH + Duration::new(secs as u64, nanos)
    } else {
        UNIX_EPOCH - Duration::from_secs(secs.unsigned_abs())
    }
}

/// Parse one packed record. Attributes appear in bitmap order, except that
/// `ATTR_CMN_ERROR` immediately follows `ATTR_CMN_RETURNED_ATTRS` (see getattrlistbulk(2)).
fn parse_record(r: &[u8], dir: &Path) -> Option<Entry> {
    let mut p = 4; // skip length
    let returned_common = rd_u32(r, p);
    let returned_file = rd_u32(r, p + 12);
    p += std::mem::size_of::<libc::attribute_set_t>();
    let err = rd_u32(r, p);
    p += 4;
    if err != 0 {
        return None; // entry vanished or unreadable; skip like Finder does
    }
    // NAME: attrreference_t { offset: i32 (relative to this field), length: u32 incl. NUL }
    let name_off = rd_i32(r, p);
    let name_len = rd_u32(r, p + 4) as usize;
    let start = (p as isize + name_off as isize) as usize;
    let name_bytes = &r[start..start + name_len.saturating_sub(1)];
    p += 8;
    let dev = rd_i32(r, p) as u32 as u64;
    p += 4;
    let objtype = rd_u32(r, p);
    p += 4;
    let created = rd_time(r, p);
    p += 16;
    let modified = rd_time(r, p);
    p += 16;
    // FNDRINFO: 32 bytes; finderFlags is the big-endian u16 at byte 8 for files and folders.
    let has_bundle = u16::from_be_bytes([r[p + 8], r[p + 9]]) & HAS_BUNDLE != 0;
    p += 32;
    let bsd_flags = rd_u32(r, p);
    p += 4;
    let inode = rd_u64(r, p);
    p += 8;
    let added = if returned_common & libc::ATTR_CMN_ADDEDTIME != 0 {
        Some(rd_time(r, p))
    } else {
        None
    };
    p += 16;
    // File attributes, packed in bit order: ALLOCSIZE (0x4) then DATALENGTH (0x200).
    let (alloc_size, size) = if objtype == VREG && returned_file != 0 {
        (rd_u64(r, p), rd_u64(r, p + 8))
    } else {
        (0, 0)
    };

    let name = String::from_utf8_lossy(name_bytes).into_owned();
    let mut flags = EntryFlags::empty();
    match objtype {
        VDIR => {
            flags.insert(EntryFlags::DIR);
            // The Finder bundle bit and known package extensions are free; any other folder
            // with an extension asks the system once per extension (apps register types like
            // .xcarchive, .scriv, .vmwarevm as packages; `com.vendor.app` folders are not).
            let pkg = has_bundle
                || extension(&name).is_some_and(|e| {
                    PACKAGE_EXTENSIONS.contains(&e.as_str())
                        || {
                            let p = dir.join(OsStr::from_bytes(name_bytes));
                            // App containers named like `com.apple.weather.menu` are never
                            // packages, even when the extension is: ask about each one.
                            if in_containers(dir) {
                                system_says_package(&p).unwrap_or(false)
                            } else {
                                ext_is_package(e, &p)
                            }
                        }
                });
            if pkg {
                flags.insert(EntryFlags::PACKAGE);
            }
        }
        VLNK => flags.insert(EntryFlags::SYMLINK),
        _ => {}
    }
    if name.starts_with('.') {
        flags.insert(EntryFlags::DOTFILE);
    }
    if bsd_flags & libc::UF_HIDDEN != 0 {
        flags.insert(EntryFlags::HIDDEN);
    }
    if bsd_flags & SF_DATALESS != 0 {
        flags.insert(EntryFlags::DATALESS);
    }
    Some(Entry {
        path: dir.join(OsStr::from_bytes(name_bytes)),
        kind: kind_for(&name, flags),
        name,
        flags,
        size,
        alloc_size,
        modified,
        created,
        added,
        dev,
        inode,
    })
}

/// Does the (lowercase) extension `ext` name a package type? Asked of the system once per
/// extension through `sample`, a folder with that extension and no bundle bit, so its answer
/// depends on the type alone. Cached for the process: the scan meets ~60k bundle-ID folders
/// (`com.apple.foo`) in ~/Library alone, at 35-63 µs per Launch Services call.
fn ext_is_package(ext: String, sample: &Path) -> bool {
    cached_package(ext, || system_says_package(sample))
}

/// The cache behind `ext_is_package`. Only a definite answer is kept: when the system can't
/// say (the folder vanished, say), this one item counts as a plain folder and the next folder
/// with that extension asks again.
fn cached_package(ext: String, ask: impl FnOnce() -> Option<bool>) -> bool {
    static CACHE: std::sync::Mutex<Option<HashMap<String, bool>>> = std::sync::Mutex::new(None);
    if let Some(&v) = CACHE.lock().unwrap().get_or_insert_default().get(&ext) {
        return v;
    }
    let Some(v) = ask() else { return false };
    let mut c = CACHE.lock().unwrap();
    let map = c.get_or_insert_default();
    if map.len() >= 4096 {
        map.clear(); // bounded: odd names (versions, dates) can each look like an extension
    }
    map.insert(ext, v);
    v
}

/// Is `dir` a folder of app sandbox containers, where Launch Services answers per folder?
fn in_containers(dir: &Path) -> bool {
    dir.file_name().is_some_and(|n| {
        let n = n.as_bytes();
        n == b"Containers" || n == b"Group Containers" || n == b"Daemon Containers"
    })
}

/// Ask Launch Services whether a folder is a package (NSURLIsPackageKey). None on an error.
fn system_says_package(p: &Path) -> Option<bool> {
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2_foundation::{NSNumber, NSString, NSURL, NSURLIsPackageKey};
    let url = NSURL::fileURLWithPath(&NSString::from_str(&p.to_string_lossy()));
    let mut out: Option<Retained<AnyObject>> = None;
    // SAFETY: valid resource key; the value is an NSNumber.
    unsafe { url.getResourceValue_forKey_error(&mut out, NSURLIsPackageKey) }.ok()?;
    Some(out?.downcast::<NSNumber>().ok()?.boolValue())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_services_errors_are_not_cached() {
        let ext = || "zzqx-error-test".to_string();
        assert!(!cached_package(ext(), || None), "an error counts as a plain folder");
        assert!(cached_package(ext(), || Some(true)), "the next folder asks again");
        assert!(cached_package(ext(), || Some(false)), "a definite answer is cached");
    }

    #[test]
    fn a_vanished_folder_is_an_error_not_an_answer() {
        let gone = std::env::temp_dir().join("ferrite-no-such-folder-zzqx.xcarchive");
        assert_eq!(system_says_package(&gone), None);
    }
}
