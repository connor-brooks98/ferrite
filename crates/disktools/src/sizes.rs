//! Honest sizes: what deleting something would actually free (spec §5.8).

use crate::walk::Found;
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// A volume's space the way System Settings counts it: purgeable space (caches macOS frees on
/// demand) is available, not used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DiskSpace {
    pub total: u64,
    pub used: u64,
    pub available: u64,
    pub purgeable: u64,
}

/// From the volume's total, its free space right now (statfs `f_bavail`, which is what
/// "will this fit right now" checks want) and its space for important usage (None when not
/// reported, e.g. on volumes without purgeable accounting).
pub fn disk_space(total: u64, available_now: u64, important: Option<u64>) -> DiskSpace {
    // Never below what's free right now (some volumes report 0 for important usage).
    let available = important.unwrap_or(0).max(available_now).min(total);
    DiskSpace {
        total,
        used: total - available,
        available,
        purgeable: available.saturating_sub(available_now),
    }
}

/// Bytes of `p` not shared with any APFS clone (`ATTR_CMNEXT_PRIVATESIZE`). None for folders,
/// on file systems that don't report it, and on errors.
pub fn private_size(p: &Path) -> Option<u64> {
    if std::fs::symlink_metadata(p).ok()?.is_dir() {
        return None;
    }
    let c = CString::new(p.as_os_str().as_bytes()).ok()?;
    let mut al = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: 0,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        forkattr: libc::ATTR_CMNEXT_PRIVATESIZE,
    };
    #[repr(C, packed(4))]
    struct Buf {
        len: u32,
        size: i64,
    }
    let mut buf = Buf { len: 0, size: 0 };
    // SAFETY: valid path, attribute list and output buffer of the stated size.
    let r = unsafe {
        libc::getattrlist(
            c.as_ptr(),
            (&raw mut al).cast(),
            (&raw mut buf).cast(),
            std::mem::size_of::<Buf>(),
            libc::FSOPT_ATTR_CMN_EXTENDED | libc::FSOPT_NOFOLLOW,
        )
    };
    let len = buf.len;
    if r != 0 || (len as usize) < std::mem::size_of::<Buf>() {
        return None;
    }
    let size = buf.size;
    u64::try_from(size).ok()
}

/// What trashing `f` (then emptying the Trash) would free: nothing for cloud-only files, the
/// private size for files, the allocated total for packages and folders.
pub fn reclaimable(f: &Found) -> u64 {
    if f.flags.is_dataless() {
        0
    } else if f.flags.is_dir() {
        f.alloc
    } else {
        private_size(&f.path).unwrap_or(f.alloc).min(f.alloc.max(f.size))
    }
}

/// A note when local Time Machine snapshots exist: they keep deleted files' space in use until
/// macOS removes them.
pub fn local_snapshot_note() -> Option<String> {
    let out = std::process::Command::new("/usr/bin/tmutil")
        .args(["listlocalsnapshotdates", "/"])
        .output()
        .ok()?;
    let n = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.trim_start().starts_with(|c: char| c.is_ascii_digit()))
        .count();
    (n > 0).then(|| {
        format!(
            "{n} local Time Machine snapshot{} may keep some of this space in use until macOS removes {}.",
            if n == 1 { "" } else { "s" },
            if n == 1 { "it" } else { "them" }
        )
    })
}

/// When an app or file was last opened (`kMDItemLastUsedDate`), as Unix seconds.
pub fn last_used(p: &Path) -> Option<i64> {
    use objc2::AnyThread;
    use objc2_foundation::{NSDate, NSMetadataItem, NSString, NSURL};
    let url = NSURL::fileURLWithPath(&NSString::from_str(&p.to_string_lossy()));
    let item = NSMetadataItem::initWithURL(NSMetadataItem::alloc(), &url)?;
    let v = item.valueForAttribute(&NSString::from_str("kMDItemLastUsedDate"))?;
    let d = v.downcast::<NSDate>().ok()?;
    Some(d.timeIntervalSince1970() as i64)
}
