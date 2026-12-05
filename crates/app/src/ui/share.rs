//! AirDrop and the Share menu.

use super::util::file_url;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSSharingService, NSSharingServiceNameSendViaAirDrop};
use objc2_foundation::NSArray;
use std::path::PathBuf;

/// Send `items` with AirDrop (opens the system AirDrop sheet).
pub fn airdrop(items: &[PathBuf]) {
    // SAFETY: NSSharingServiceNameSendViaAirDrop is a valid service name constant.
    let Some(svc) =
        (unsafe { NSSharingService::sharingServiceNamed(NSSharingServiceNameSendViaAirDrop) })
    else {
        super::util::show_error(
            "AirDrop isn't available",
            "Turn on Wi-Fi and Bluetooth, then try again.",
        );
        return;
    };
    let urls: Vec<Retained<AnyObject>> = items
        .iter()
        .map(|p| file_url(p).into_super().into_super())
        .collect();
    // SAFETY: file URLs are valid sharing items.
    unsafe { svc.performWithItems(&NSArray::from_retained_slice(&urls)) };
}
