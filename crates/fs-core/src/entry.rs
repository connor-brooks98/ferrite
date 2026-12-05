use crate::kind::Kind;
use std::ops::BitOr;
use std::path::PathBuf;
use std::time::SystemTime;

/// One item in a folder, as read from the file system.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub kind: Kind,
    pub flags: EntryFlags,
    /// Logical size in bytes (0 for folders).
    pub size: u64,
    /// Bytes allocated on disk (0 for folders and for cloud-only files).
    pub alloc_size: u64,
    pub modified: SystemTime,
    pub created: SystemTime,
    pub added: Option<SystemTime>,
    pub dev: u64,
    pub inode: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct EntryFlags(u32);

impl EntryFlags {
    pub const DIR: Self = Self(1 << 0);
    pub const PACKAGE: Self = Self(1 << 1);
    pub const SYMLINK: Self = Self(1 << 2);
    /// `UF_HIDDEN` is set (chflags hidden).
    pub const HIDDEN: Self = Self(1 << 3);
    /// The name starts with a dot.
    pub const DOTFILE: Self = Self(1 << 4);
    /// Cloud-only file whose contents are not on this disk (`SF_DATALESS`).
    pub const DATALESS: Self = Self(1 << 5);
    pub const ALIAS: Self = Self(1 << 6);

    pub const fn empty() -> Self {
        Self(0)
    }
    /// Raw bits, for compact storage (fits in a u8).
    pub const fn bits(self) -> u32 {
        self.0
    }
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }
    pub const fn is_dir(self) -> bool {
        self.contains(Self::DIR)
    }
    pub const fn is_package(self) -> bool {
        self.contains(Self::PACKAGE)
    }
    /// Hidden the way Finder hides things: a dotfile or `UF_HIDDEN`.
    pub const fn is_hidden(self) -> bool {
        self.0 & (Self::DOTFILE.0 | Self::HIDDEN.0) != 0
    }
    pub const fn is_dataless(self) -> bool {
        self.contains(Self::DATALESS)
    }
}

impl BitOr for EntryFlags {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}
