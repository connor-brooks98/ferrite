use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum FsError {
    #[error("you don't have permission to access {0:?}")]
    PermissionDenied(PathBuf),
    #[error("{0:?} doesn't exist")]
    NotFound(PathBuf),
    #[error("an item named {0:?} already exists")]
    Conflict(PathBuf),
    #[error("a folder can't be moved or copied into itself")]
    IntoItself,
    #[error("{0:?} isn't a valid name")]
    InvalidName(String),
    #[error("the operation was cancelled")]
    Cancelled,
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl FsError {
    /// Map an OS error for `path` to the most specific variant.
    pub(crate) fn from_io(err: std::io::Error, path: &std::path::Path) -> Self {
        match err.raw_os_error() {
            Some(libc::EACCES) | Some(libc::EPERM) => FsError::PermissionDenied(path.to_path_buf()),
            Some(libc::ENOENT) => FsError::NotFound(path.to_path_buf()),
            _ => FsError::Io(err),
        }
    }
}
