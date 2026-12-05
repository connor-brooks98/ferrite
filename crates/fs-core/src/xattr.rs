//! Minimal extended-attribute helpers (no symlink following, like Finder).

use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

fn c(p: &Path) -> io::Result<CString> {
    CString::new(p.as_os_str().as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
}

/// `Ok(None)` when the attribute isn't set.
pub fn get(p: &Path, name: &str) -> io::Result<Option<Vec<u8>>> {
    let (cp, cn) = (c(p)?, CString::new(name).unwrap());
    // SAFETY: null buffer asks for the size.
    let size = unsafe {
        libc::getxattr(
            cp.as_ptr(),
            cn.as_ptr(),
            std::ptr::null_mut(),
            0,
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    if size < 0 {
        let e = io::Error::last_os_error();
        return if e.raw_os_error() == Some(libc::ENOATTR) {
            Ok(None)
        } else {
            Err(e)
        };
    }
    let mut buf = vec![0u8; size as usize];
    // SAFETY: buf has `size` bytes.
    let n = unsafe {
        libc::getxattr(
            cp.as_ptr(),
            cn.as_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    buf.truncate(n as usize);
    Ok(Some(buf))
}

pub fn set(p: &Path, name: &str, value: &[u8]) -> io::Result<()> {
    let (cp, cn) = (c(p)?, CString::new(name).unwrap());
    // SAFETY: value is a valid slice.
    let rc = unsafe {
        libc::setxattr(
            cp.as_ptr(),
            cn.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    if rc != 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Remove the attribute; absent is fine.
pub fn remove(p: &Path, name: &str) -> io::Result<()> {
    let (cp, cn) = (c(p)?, CString::new(name).unwrap());
    // SAFETY: valid C strings.
    let rc = unsafe { libc::removexattr(cp.as_ptr(), cn.as_ptr(), libc::XATTR_NOFOLLOW) };
    if rc != 0 {
        let e = io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::ENOATTR) {
            return Err(e);
        }
    }
    Ok(())
}
