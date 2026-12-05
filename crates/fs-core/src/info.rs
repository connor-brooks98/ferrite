//! Get Info setters: permissions, hidden extension, comments.

use crate::error::FsError;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{NSNumber, NSString, NSURL, NSURLHasHiddenExtensionKey};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

const COMMENT_XATTR: &str = "com.apple.metadata:kMDItemFinderComment";

/// Set POSIX permission bits (e.g. 0o644). `EPERM` comes back as `PermissionDenied`, so the UI
/// can ask for an administrator password.
pub fn set_permissions(p: &Path, mode: u32) -> Result<(), FsError> {
    fs::set_permissions(p, fs::Permissions::from_mode(mode)).map_err(|e| FsError::from_io(e, p))
}

fn url(p: &Path) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(&p.to_string_lossy()))
}

pub fn set_hidden_extension(p: &Path, hidden: bool) -> Result<(), FsError> {
    let n = NSNumber::new_bool(hidden);
    // SAFETY: NSURLHasHiddenExtensionKey takes an NSNumber.
    unsafe { url(p).setResourceValue_forKey_error(Some(&n), NSURLHasHiddenExtensionKey) }
        .map_err(|e| FsError::Io(std::io::Error::other(e.localizedDescription().to_string())))
}

pub fn has_hidden_extension(p: &Path) -> bool {
    let mut out: Option<Retained<AnyObject>> = None;
    // SAFETY: valid key; result is an NSNumber when present.
    let ok = unsafe { url(p).getResourceValue_forKey_error(&mut out, NSURLHasHiddenExtensionKey) }
        .is_ok();
    ok && out
        .and_then(|o| o.downcast::<NSNumber>().ok())
        .is_some_and(|n| n.boolValue())
}

/// Spotlight comment. Finder also keeps its own copy in `.DS_Store`, so Finder may not show a
/// comment written here; Spotlight and Ferrite will.
pub fn set_comment(p: &Path, text: &str) -> Result<(), FsError> {
    if text.is_empty() {
        return crate::xattr::remove(p, COMMENT_XATTR).map_err(|e| FsError::from_io(e, p));
    }
    let mut buf = Vec::new();
    plist::Value::String(text.to_string())
        .to_writer_binary(&mut buf)
        .map_err(|e| FsError::Io(std::io::Error::other(e)))?;
    crate::xattr::set(p, COMMENT_XATTR, &buf).map_err(|e| FsError::from_io(e, p))
}

pub fn read_comment(p: &Path) -> Option<String> {
    let bytes = crate::xattr::get(p, COMMENT_XATTR).ok()??;
    let s = plist::from_bytes::<plist::Value>(&bytes)
        .ok()?
        .into_string()?;
    (!s.is_empty()).then_some(s)
}

/// Rebuild a mode from Get Info's three access levels (owner, group, everyone), each 6 / 4 / 2 / 0
/// (read-write / read / write / none). Execute bits are kept as they were for files — changing
/// "everyone" must not stop a script from running — and follow read for folders (search access).
/// File-type and setuid/setgid/sticky bits are preserved.
pub fn mode_from_levels(old: u32, levels: [u32; 3], is_dir: bool) -> u32 {
    let mut mode = old & !0o777;
    for (i, level) in levels.iter().enumerate() {
        let shift = 6 - 3 * i as u32;
        let rw = level & 0o6;
        // "No Access" clears everything; otherwise a file keeps its execute bit.
        let x = if is_dir {
            (rw >> 2) & 1
        } else if rw == 0 {
            0
        } else {
            (old >> shift) & 1
        };
        mode |= (rw | x) << shift;
    }
    mode
}
