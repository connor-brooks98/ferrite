//! Finder tags, stored in the `com.apple.metadata:_kMDItemUserTags` xattr as a binary
//! plist array of "Name\nColorNumber" strings.

use crate::error::FsError;
use std::path::Path;

const TAGS_XATTR: &str = "com.apple.metadata:_kMDItemUserTags";

/// Tags on `p`. Missing or unreadable tag data reads as no tags.
pub fn read_tags(p: &Path) -> Vec<Tag> {
    let Ok(Some(bytes)) = crate::xattr::get(p, TAGS_XATTR) else {
        return Vec::new();
    };
    let Ok(plist::Value::Array(items)) = plist::from_bytes::<plist::Value>(&bytes) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|v| v.as_string())
        .map(|s| match s.rsplit_once('\n') {
            Some((name, n)) => Tag {
                name: name.to_string(),
                color: TagColor::from_number(n.parse().unwrap_or(0)),
            },
            None => Tag {
                name: s.to_string(),
                color: TagColor::None,
            },
        })
        .collect()
}

/// Replace the tags on `p`. An empty list removes the attribute.
pub fn write_tags(p: &Path, tags: &[Tag]) -> Result<(), FsError> {
    if tags.is_empty() {
        return crate::xattr::remove(p, TAGS_XATTR).map_err(|e| FsError::from_io(e, p));
    }
    let arr = plist::Value::Array(
        tags.iter()
            .map(|t| plist::Value::String(format!("{}\n{}", t.name, t.color as u8)))
            .collect(),
    );
    let mut buf = Vec::new();
    arr.to_writer_binary(&mut buf)
        .map_err(|e| FsError::Io(std::io::Error::other(e)))?;
    crate::xattr::set(p, TAGS_XATTR, &buf).map_err(|e| FsError::from_io(e, p))
}

/// Finder's tag color numbers, as stored after the newline in `_kMDItemUserTags`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[repr(u8)]
pub enum TagColor {
    None = 0,
    Gray = 1,
    Green = 2,
    Purple = 3,
    Blue = 4,
    Yellow = 5,
    Red = 6,
    Orange = 7,
}

impl TagColor {
    pub fn from_number(n: u8) -> Self {
        match n {
            1 => Self::Gray,
            2 => Self::Green,
            3 => Self::Purple,
            4 => Self::Blue,
            5 => Self::Yellow,
            6 => Self::Red,
            7 => Self::Orange,
            _ => Self::None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Tag {
    pub name: String,
    pub color: TagColor,
}

impl Tag {
    /// The seven standard color tags, in Finder's sidebar order.
    pub fn standard() -> Vec<Tag> {
        [
            ("Red", TagColor::Red),
            ("Orange", TagColor::Orange),
            ("Yellow", TagColor::Yellow),
            ("Green", TagColor::Green),
            ("Blue", TagColor::Blue),
            ("Purple", TagColor::Purple),
            ("Gray", TagColor::Gray),
        ]
        .into_iter()
        .map(|(n, c)| Tag {
            name: n.into(),
            color: c,
        })
        .collect()
    }
}
