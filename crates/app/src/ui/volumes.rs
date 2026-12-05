//! Local mounted volumes and their UUIDs (for one index file per volume).

use super::util::{file_url, url_path};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{
    NSArray, NSFileManager, NSNumber, NSString, NSURL, NSURLVolumeIsLocalKey,
    NSURLVolumeUUIDStringKey, NSVolumeEnumerationOptions,
};
use std::path::{Path, PathBuf};

fn resource(u: &NSURL, key: &NSString) -> Option<Retained<AnyObject>> {
    let mut out: Option<Retained<AnyObject>> = None;
    // SAFETY: valid resource key.
    unsafe { u.getResourceValue_forKey_error(&mut out, key) }.ok()?;
    out
}

/// Mounted, browsable, local (not network) volumes.
pub fn local_volumes() -> Vec<PathBuf> {
    // SAFETY: valid resource keys.
    let keys = unsafe { NSArray::from_slice(&[NSURLVolumeIsLocalKey]) };
    let urls = NSFileManager::defaultManager()
        .mountedVolumeURLsIncludingResourceValuesForKeys_options(
            Some(&keys),
            NSVolumeEnumerationOptions::SkipHiddenVolumes,
        );
    urls.iter()
        .flat_map(|a| a.iter())
        .filter(|u| {
            // SAFETY: valid key.
            resource(u, unsafe { NSURLVolumeIsLocalKey })
                .and_then(|v| v.downcast::<NSNumber>().ok())
                .is_some_and(|n| n.boolValue())
        })
        .filter_map(|u| url_path(&u))
        .collect()
}

/// The volume's UUID ("XXXXXXXX-XXXX-…" → 16 bytes), if it has one.
pub fn volume_uuid(root: &Path) -> Option<[u8; 16]> {
    // SAFETY: valid key.
    let s = resource(&file_url(root), unsafe { NSURLVolumeUUIDStringKey })?
        .downcast::<NSString>()
        .ok()?
        .to_string();
    let hex: String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if hex.len() != 32 {
        return None;
    }
    let bytes: Vec<u8> = (0..32)
        .step_by(2)
        .filter_map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok())
        .collect();
    bytes.try_into().ok()
}
