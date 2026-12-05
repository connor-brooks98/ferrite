//! Shared rendering bits for all views: icons, kind names, dates, sizes, tag dots, cloud badge.

use super::util::ns;
use crate::model::LruCache;
use fs_core::{Entry, Kind, TagColor};
use objc2::AnyThread;
use objc2::rc::Retained;
use objc2_app_kit::{NSColor, NSFont, NSImage, NSWorkspace};
use objc2_foundation::{
    NSAttributedString, NSByteCountFormatter, NSByteCountFormatterCountStyle, NSCopying, NSDate,
    NSDateFormatter, NSDateFormatterStyle, NSDictionary, NSMutableAttributedString, NSSize,
    NSString,
};
use objc2_uniform_type_identifiers::UTType;
use std::cell::RefCell;
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

thread_local! {
    static ICONS: RefCell<LruCache<String, Retained<NSImage>>> = RefCell::new(LruCache::new(2000));
    static KINDS: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
    static DATE_FMT: Retained<NSDateFormatter> = {
        let f = NSDateFormatter::new();
        f.setDateStyle(NSDateFormatterStyle::MediumStyle);
        f.setTimeStyle(NSDateFormatterStyle::ShortStyle);
        f.setDoesRelativeDateFormatting(true);
        f
    };
}

/// Plain files share an icon per extension; folders, packages and apps get their own.
fn icon_key(e: &Entry) -> String {
    if e.flags.is_dir() || e.flags.is_package() || e.kind == Kind::Application {
        e.path.to_string_lossy().into_owned()
    } else {
        format!(
            "ext:{}",
            e.name
                .rsplit_once('.')
                .map_or("", |(_, x)| x)
                .to_ascii_lowercase()
        )
    }
}

pub fn icon_for(e: &Entry, size: f64) -> Retained<NSImage> {
    let key = icon_key(e);
    let img = ICONS
        .with(|c| c.borrow_mut().get(&key).cloned())
        .unwrap_or_else(|| {
            let img = NSWorkspace::sharedWorkspace().iconForFile(&ns(&e.path.to_string_lossy()));
            ICONS.with(|c| c.borrow_mut().put(key, img.clone()));
            img
        });
    // NSImage size is a drawing hint; icons are multi-resolution so this stays crisp.
    let copy: Retained<NSImage> = img.copy();
    copy.setSize(NSSize::new(size, size));
    copy
}

/// Finder's Kind column text ("PDF document", "Folder", …), cached per extension.
pub fn kind_name(e: &Entry) -> String {
    if e.flags.is_dir() && !e.flags.is_package() {
        return "Folder".into();
    }
    if e.flags.contains(fs_core::EntryFlags::SYMLINK) {
        return "Alias".into();
    }
    let ext = e
        .name
        .rsplit_once('.')
        .map(|(_, x)| x.to_ascii_lowercase())
        .unwrap_or_default();
    KINDS.with(|k| {
        if let Some(s) = k.borrow().get(&ext) {
            return s.clone();
        }
        let s = if ext.is_empty() {
            "Document".to_string()
        } else {
            UTType::typeWithFilenameExtension(&ns(&ext))
                .and_then(|t| t.localizedDescription())
                .map(|d| capitalize(&d.to_string()))
                .unwrap_or_else(|| format!("{} file", ext.to_uppercase()))
        };
        k.borrow_mut().insert(ext, s.clone());
        s
    })
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

pub fn format_date(t: SystemTime) -> String {
    let secs = t
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let d = NSDate::dateWithTimeIntervalSince1970(secs);
    DATE_FMT.with(|f| f.stringFromDate(&d).to_string())
}

pub fn format_size(e: &Entry) -> String {
    if e.flags.is_dir() && e.size == 0 {
        return "--".into(); // not indexed yet (or empty)
    }
    NSByteCountFormatter::stringFromByteCount_countStyle(
        e.size as i64,
        NSByteCountFormatterCountStyle::File,
    )
    .to_string()
}

pub fn tag_color(c: TagColor) -> Retained<NSColor> {
    match c {
        TagColor::Red => NSColor::systemRedColor(),
        TagColor::Orange => NSColor::systemOrangeColor(),
        TagColor::Yellow => NSColor::systemYellowColor(),
        TagColor::Green => NSColor::systemGreenColor(),
        TagColor::Blue => NSColor::systemBlueColor(),
        TagColor::Purple => NSColor::systemPurpleColor(),
        TagColor::Gray => NSColor::systemGrayColor(),
        TagColor::None => NSColor::clearColor(),
    }
}

/// "●●" in tag colors, for the end of a name cell. Empty when untagged or colorless.
pub fn tag_dots(tags: &[fs_core::Tag]) -> Retained<NSAttributedString> {
    let out = NSMutableAttributedString::new();
    for t in tags.iter().filter(|t| t.color != TagColor::None) {
        let color = tag_color(t.color);
        // SAFETY: NSForegroundColorAttributeName / NSFontAttributeName take NSColor / NSFont.
        let attrs = unsafe {
            NSDictionary::from_slices(
                &[
                    objc2_app_kit::NSForegroundColorAttributeName,
                    objc2_app_kit::NSFontAttributeName,
                ],
                &[
                    color.as_ref() as &objc2::runtime::AnyObject,
                    NSFont::systemFontOfSize(9.0).as_ref(),
                ],
            )
        };
        let piece = unsafe {
            NSAttributedString::initWithString_attributes(
                NSAttributedString::alloc(),
                &NSString::from_str("●"),
                Some(&attrs),
            )
        };
        out.appendAttributedString(&piece);
    }
    out.into_super()
}

pub fn cloud_badge() -> Option<Retained<NSImage>> {
    NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &ns("icloud"),
        Some(&ns("In iCloud")),
    )
}
