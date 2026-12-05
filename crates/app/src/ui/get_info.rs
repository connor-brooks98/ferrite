//! Get Info (⌘I): one window per item with name, facts, tags, comments, "Hide extension",
//! Open with ▸ Change All…, and Sharing & Permissions.

use super::cell_render::{format_date, icon_for, kind_name};
use super::util::{background_mode, display_name, file_url, ns, url_path};
use fs_core::{Entry, Tag, TagColor, read_comment, read_tags};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSBackingStoreType, NSButton, NSFont, NSImageView, NSPopUpButton, NSStackView, NSTextField,
    NSUserInterfaceLayoutOrientation, NSView, NSWindow, NSWindowDelegate, NSWindowStyleMask,
    NSWorkspace,
};
use objc2_foundation::{
    MainThreadMarker, NSByteCountFormatter, NSByteCountFormatterCountStyle, NSNotification,
    NSObjectProtocol, NSPoint, NSRect, NSSize,
};
use std::cell::RefCell;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

thread_local! {
    /// Open Get Info windows (kept alive until closed).
    static OPEN: RefCell<Vec<Retained<GetInfoController>>> = const { RefCell::new(Vec::new()) };
}

/// POSIX access levels in Finder's words.
const LEVELS: &[(&str, u32)] = &[
    ("Read & Write", 6),
    ("Read only", 4),
    ("Write only (Drop Box)", 2),
    ("No Access", 0),
];

pub struct InfoIvars {
    path: RefCell<PathBuf>,
    window: RefCell<Option<Retained<NSWindow>>>,
    name: RefCell<Option<Retained<NSTextField>>>,
    tags: RefCell<Option<Retained<NSTextField>>>,
    comment: RefCell<Option<Retained<NSTextField>>>,
    hide_ext: RefCell<Option<Retained<NSButton>>>,
    open_with: RefCell<Option<Retained<NSPopUpButton>>>,
    apps: RefCell<Vec<PathBuf>>,
    perms: RefCell<Vec<Retained<NSPopUpButton>>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "FerriteGetInfoController"]
    #[ivars = InfoIvars]
    pub struct GetInfoController;

    unsafe impl NSObjectProtocol for GetInfoController {}

    unsafe impl NSWindowDelegate for GetInfoController {
        #[unsafe(method(windowWillClose:))]
        fn will_close(&self, _n: &NSNotification) {
            self.closed();
        }
    }

    impl GetInfoController {
        #[unsafe(method(nameChanged:))]
        fn name_changed(&self, _s: Option<&AnyObject>) {
            self.apply_name();
        }
        #[unsafe(method(tagsChanged:))]
        fn tags_changed(&self, _s: Option<&AnyObject>) {
            self.apply_tags();
        }
        #[unsafe(method(commentChanged:))]
        fn comment_changed(&self, _s: Option<&AnyObject>) {
            self.apply_comment();
        }
        #[unsafe(method(hideExtensionChanged:))]
        fn hide_ext_changed(&self, _s: Option<&AnyObject>) {
            self.apply_hide_ext();
        }
        #[unsafe(method(openWithChanged:))]
        fn open_with_changed(&self, _s: Option<&AnyObject>) {}
        #[unsafe(method(changeAll:))]
        fn change_all(&self, _s: Option<&AnyObject>) {
            self.apply_change_all();
        }
        #[unsafe(method(permissionChanged:))]
        fn permission_changed(&self, _s: Option<&AnyObject>) {
            self.apply_permissions();
        }
    }
);

/// Show a Get Info window for `path` (bring an existing one forward if already open).
pub fn show(mtm: MainThreadMarker, path: &Path) -> Option<Retained<GetInfoController>> {
    if let Some(existing) = OPEN.with(|o| {
        o.borrow()
            .iter()
            .find(|c| *c.ivars().path.borrow() == path)
            .cloned()
    }) {
        if let Some(w) = existing.ivars().window.borrow().as_ref() {
            w.makeKeyAndOrderFront(None);
        }
        return Some(existing);
    }
    let entry = entry_for(path)?;
    let c = GetInfoController::new(mtm, &entry);
    OPEN.with(|o| o.borrow_mut().push(c.clone()));
    Some(c)
}

/// The listing entry for one path (re-read from its folder so all fields are filled).
fn entry_for(path: &Path) -> Option<Entry> {
    let parent = path.parent()?;
    fs_core::read_dir_bulk(parent)
        .ok()?
        .into_iter()
        .find(|e| e.path == path)
}

fn label(mtm: MainThreadMarker, text: &str, bold: bool) -> Retained<NSTextField> {
    let l = NSTextField::wrappingLabelWithString(&ns(text), mtm);
    let font = if bold {
        NSFont::boldSystemFontOfSize(12.0)
    } else {
        NSFont::systemFontOfSize(12.0)
    };
    l.setFont(Some(&font));
    l.setSelectable(true);
    l
}

fn row(mtm: MainThreadMarker, key: &str, value: &NSView) -> Retained<NSStackView> {
    let k = label(mtm, key, false);
    k.setTextColor(Some(&objc2_app_kit::NSColor::secondaryLabelColor()));
    k.setAlignment(objc2_app_kit::NSTextAlignment::Right);
    k.widthAnchor()
        .constraintEqualToConstant(90.0)
        .setActive(true);
    let views: [&NSView; 2] = [&k, value];
    let s = NSStackView::stackViewWithViews(&objc2_foundation::NSArray::from_slice(&views), mtm);
    s.setOrientation(NSUserInterfaceLayoutOrientation::Horizontal);
    s.setSpacing(8.0);
    s
}

fn bytes(n: u64) -> String {
    NSByteCountFormatter::stringFromByteCount_countStyle(
        n as i64,
        NSByteCountFormatterCountStyle::File,
    )
    .to_string()
}

fn user_name(uid: u32) -> String {
    // SAFETY: getpwuid returns a pointer into static storage (or null).
    let pw = unsafe { libc::getpwuid(uid) };
    if pw.is_null() {
        return uid.to_string();
    }
    // SAFETY: pw is non-null; pw_name is a valid C string.
    unsafe { std::ffi::CStr::from_ptr((*pw).pw_name) }
        .to_string_lossy()
        .into_owned()
}

fn group_name(gid: u32) -> String {
    // SAFETY: as above, for groups.
    let gr = unsafe { libc::getgrgid(gid) };
    if gr.is_null() {
        return gid.to_string();
    }
    // SAFETY: gr is non-null; gr_name is a valid C string.
    unsafe { std::ffi::CStr::from_ptr((*gr).gr_name) }
        .to_string_lossy()
        .into_owned()
}

impl GetInfoController {
    fn new(mtm: MainThreadMarker, e: &Entry) -> Retained<Self> {
        let ivars = InfoIvars {
            path: RefCell::new(e.path.clone()),
            window: RefCell::new(None),
            name: RefCell::new(None),
            tags: RefCell::new(None),
            comment: RefCell::new(None),
            hide_ext: RefCell::new(None),
            open_with: RefCell::new(None),
            apps: RefCell::new(Vec::new()),
            perms: RefCell::new(Vec::new()),
        };
        let this = Self::alloc(mtm).set_ivars(ivars);
        // SAFETY: NSObject's init has this signature.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.build(e);
        this
    }

    fn target(&self) -> Option<&AnyObject> {
        Some(self.as_ref())
    }

    fn build(&self, e: &Entry) {
        let mtm = self.mtm();
        // SAFETY: standard window creation; released-when-closed is turned off below.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(380.0, 600.0)),
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Miniaturizable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: the controller keeps the window alive until it closes.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&ns(&format!("{} Info", display_name(&e.path))));
        window.setDelegate(Some(ProtocolObject::from_ref(self)));

        let stack = NSStackView::new(mtm);
        stack.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
        stack.setAlignment(objc2_app_kit::NSLayoutAttribute::Leading);
        stack.setSpacing(8.0);
        stack.setEdgeInsets(objc2_foundation::NSEdgeInsets {
            top: 16.0,
            left: 16.0,
            bottom: 16.0,
            right: 16.0,
        });

        // Header: big icon + editable name.
        let icon = NSImageView::imageViewWithImage(&icon_for(e, 64.0), mtm);
        let name = NSTextField::textFieldWithString(&ns(&e.name), mtm);
        name.setFont(Some(&NSFont::boldSystemFontOfSize(14.0)));
        // SAFETY: self implements nameChanged: and outlives the field.
        unsafe {
            name.setTarget(self.target());
            name.setAction(Some(sel!(nameChanged:)));
        }
        name.widthAnchor()
            .constraintEqualToConstant(260.0)
            .setActive(true);
        let header_views: [&NSView; 2] = [&icon, &name];
        let header = NSStackView::stackViewWithViews(
            &objc2_foundation::NSArray::from_slice(&header_views),
            mtm,
        );
        header.setSpacing(12.0);
        stack.addArrangedSubview(&header);

        let size_text = if e.flags.is_dir() && !e.flags.is_package() {
            match (
                super::index_service::folder_size(&e.path),
                super::index_service::item_count(&e.path),
            ) {
                (Some((_, on_disk)), Some(n)) => format!(
                    "{} on disk ({} item{})",
                    bytes(on_disk),
                    super::index_service::group(n),
                    if n == 1 { "" } else { "s" }
                ),
                _ => "-- (still indexing)".to_string(),
            }
        } else if e.flags.is_dataless() {
            format!("{} (stored in iCloud, 0 bytes on disk)", bytes(e.size))
        } else {
            format!("{} ({} on disk)", bytes(e.size), bytes(e.alloc_size))
        };
        let facts = [
            ("Kind:", kind_name(e)),
            ("Size:", size_text),
            (
                "Where:",
                e.path
                    .parent()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            ),
            ("Created:", format_date(e.created)),
            ("Modified:", format_date(e.modified)),
            (
                "Added:",
                e.added.map(format_date).unwrap_or_else(|| "--".into()),
            ),
        ];
        for (k, v) in facts {
            let l = label(mtm, &v, false);
            l.setPreferredMaxLayoutWidth(250.0);
            stack.addArrangedSubview(&row(mtm, k, &l));
        }

        // Tags (comma-separated names; color names map to Finder's colors).
        let tag_text = read_tags(&e.path)
            .iter()
            .map(|t| t.name.clone())
            .collect::<Vec<_>>()
            .join(", ");
        let tags = NSTextField::textFieldWithString(&ns(&tag_text), mtm);
        tags.setPlaceholderString(Some(&ns("Add Tags…")));
        // SAFETY: as above.
        unsafe {
            tags.setTarget(self.target());
            tags.setAction(Some(sel!(tagsChanged:)));
        }
        tags.widthAnchor()
            .constraintEqualToConstant(250.0)
            .setActive(true);
        stack.addArrangedSubview(&row(mtm, "Tags:", &tags));

        let comment =
            NSTextField::textFieldWithString(&ns(&read_comment(&e.path).unwrap_or_default()), mtm);
        comment.setPlaceholderString(Some(&ns("Comments")));
        // SAFETY: as above.
        unsafe {
            comment.setTarget(self.target());
            comment.setAction(Some(sel!(commentChanged:)));
        }
        comment
            .widthAnchor()
            .constraintEqualToConstant(250.0)
            .setActive(true);
        stack.addArrangedSubview(&row(mtm, "Comments:", &comment));

        // SAFETY: self implements hideExtensionChanged:.
        let hide = unsafe {
            NSButton::checkboxWithTitle_target_action(
                &ns("Hide extension"),
                self.target(),
                Some(sel!(hideExtensionChanged:)),
                mtm,
            )
        };
        hide.setState(if fs_core::has_hidden_extension(&e.path) {
            1
        } else {
            0
        });
        stack.addArrangedSubview(&hide);

        // Open with (files only).
        if !e.flags.is_dir() || e.flags.is_package() && e.kind != fs_core::Kind::Application {
            let ws = NSWorkspace::sharedWorkspace();
            let url = file_url(&e.path);
            let default = ws
                .URLForApplicationToOpenURL(&url)
                .and_then(|u| url_path(&u));
            let mut apps: Vec<PathBuf> = ws
                .URLsForApplicationsToOpenURL(&url)
                .iter()
                .filter_map(|u| url_path(&u))
                .collect();
            apps.sort_by_key(|a| (Some(a) != default.as_ref(), display_name(a).to_lowercase()));
            apps.dedup();
            let popup = NSPopUpButton::initWithFrame_pullsDown(
                NSPopUpButton::alloc(mtm),
                NSRect::ZERO,
                false,
            );
            for a in &apps {
                let t = if Some(a) == default.as_ref() {
                    format!("{} (default)", display_name(a))
                } else {
                    display_name(a)
                };
                popup.addItemWithTitle(&ns(&t));
            }
            // SAFETY: self implements changeAll:.
            let change_all = unsafe {
                NSButton::buttonWithTitle_target_action(
                    &ns("Change All…"),
                    self.target(),
                    Some(sel!(changeAll:)),
                    mtm,
                )
            };
            let ow_views: [&NSView; 2] = [&popup, &change_all];
            let ow = NSStackView::stackViewWithViews(
                &objc2_foundation::NSArray::from_slice(&ow_views),
                mtm,
            );
            stack.addArrangedSubview(&label(mtm, "Open with:", true));
            stack.addArrangedSubview(&ow);
            *self.ivars().open_with.borrow_mut() = Some(popup);
            *self.ivars().apps.borrow_mut() = apps;
        }

        // Sharing & Permissions: owner / group / everyone.
        stack.addArrangedSubview(&label(mtm, "Sharing & Permissions:", true));
        if let Ok(md) = std::fs::symlink_metadata(&e.path) {
            let mode = md.permissions().mode();
            let who = [
                (user_name(md.uid()) + " (Me)", (mode >> 6) & 0o7),
                (group_name(md.gid()), (mode >> 3) & 0o7),
                ("everyone".to_string(), mode & 0o7),
            ];
            let mut popups = Vec::new();
            for (name, bits) in who {
                let p = NSPopUpButton::initWithFrame_pullsDown(
                    NSPopUpButton::alloc(mtm),
                    NSRect::ZERO,
                    false,
                );
                for (t, _) in LEVELS {
                    p.addItemWithTitle(&ns(t));
                }
                let level = bits & 0o6;
                let idx = LEVELS.iter().position(|(_, v)| *v == level).unwrap_or(3);
                p.selectItemAtIndex(idx as isize);
                // SAFETY: self implements permissionChanged:.
                unsafe {
                    p.setTarget(self.target());
                    p.setAction(Some(sel!(permissionChanged:)));
                }
                stack.addArrangedSubview(&row(mtm, &name, &p));
                popups.push(p);
            }
            *self.ivars().perms.borrow_mut() = popups;
        }

        window.setContentView(Some(&stack));
        window.center();
        if background_mode() {
            window.orderBack(None);
        } else {
            window.makeKeyAndOrderFront(None);
        }
        *self.ivars().window.borrow_mut() = Some(window);
        *self.ivars().name.borrow_mut() = Some(name);
        *self.ivars().tags.borrow_mut() = Some(tags);
        *self.ivars().comment.borrow_mut() = Some(comment);
        *self.ivars().hide_ext.borrow_mut() = Some(hide);
    }

    fn path(&self) -> PathBuf {
        self.ivars().path.borrow().clone()
    }

    fn fail(&self, what: &str, e: &dyn std::fmt::Display) {
        if !background_mode() {
            super::util::show_error(what, &e.to_string());
        }
    }

    pub fn apply_name(&self) {
        let Some(new) = self
            .ivars()
            .name
            .borrow()
            .as_ref()
            .map(|f| f.stringValue().to_string())
        else {
            return;
        };
        let old = self.path();
        if new.trim().is_empty() || Some(new.as_str()) == old.file_name().and_then(|n| n.to_str()) {
            return;
        }
        match fs_core::rename_item(&old, new.trim()) {
            Ok(p) => {
                super::ops_queue::record(fs_core::UndoRecord::Renamed {
                    from: old,
                    to: p.clone(),
                });
                if let Some(w) = self.ivars().window.borrow().as_ref() {
                    w.setTitle(&ns(&format!("{} Info", display_name(&p))));
                }
                *self.ivars().path.borrow_mut() = p;
            }
            Err(e) => self.fail("The item couldn't be renamed.", &e),
        }
    }

    pub fn apply_tags(&self) {
        let Some(text) = self
            .ivars()
            .tags
            .borrow()
            .as_ref()
            .map(|f| f.stringValue().to_string())
        else {
            return;
        };
        let standard = Tag::standard();
        let tags: Vec<Tag> = text
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|n| {
                standard
                    .iter()
                    .find(|t| t.name.eq_ignore_ascii_case(n))
                    .cloned()
                    .unwrap_or(Tag {
                        name: n.into(),
                        color: TagColor::None,
                    })
            })
            .collect();
        if let Err(e) = fs_core::write_tags(&self.path(), &tags) {
            self.fail("The tags couldn't be changed.", &e);
        }
    }

    pub fn apply_comment(&self) {
        let Some(text) = self
            .ivars()
            .comment
            .borrow()
            .as_ref()
            .map(|f| f.stringValue().to_string())
        else {
            return;
        };
        if let Err(e) = fs_core::set_comment(&self.path(), &text) {
            self.fail("The comment couldn't be saved.", &e);
        }
    }

    pub fn apply_hide_ext(&self) {
        let Some(on) = self
            .ivars()
            .hide_ext
            .borrow()
            .as_ref()
            .map(|b| b.state() == 1)
        else {
            return;
        };
        if let Err(e) = fs_core::set_hidden_extension(&self.path(), on) {
            self.fail("The setting couldn't be changed.", &e);
        }
    }

    /// Change All…: make the chosen app the default for every file of this type.
    fn apply_change_all(&self) {
        let Some(idx) = self
            .ivars()
            .open_with
            .borrow()
            .as_ref()
            .map(|p| p.indexOfSelectedItem())
        else {
            return;
        };
        let Some(app) = self.ivars().apps.borrow().get(idx.max(0) as usize).cloned() else {
            return;
        };
        let path = self.path();
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !background_mode() {
            let alert = objc2_app_kit::NSAlert::new(self.mtm());
            alert.setMessageText(&ns(&format!(
                "Use “{}” to open all “.{ext}” documents?",
                display_name(&app)
            )));
            alert.addButtonWithTitle(&ns("Continue"));
            alert.addButtonWithTitle(&ns("Cancel"));
            if alert.runModal() != objc2_app_kit::NSAlertFirstButtonReturn {
                return;
            }
        }
        set_default_app(&app, &path);
    }

    /// Owner/group/everyone popups → mode bits. Folders keep "x" wherever "r" is granted.
    pub fn apply_permissions(&self) {
        let path = self.path();
        let is_dir = path.is_dir();
        let popups = self.ivars().perms.borrow();
        let old = std::fs::symlink_metadata(&path)
            .map(|m| m.permissions().mode())
            .unwrap_or(0);
        let mut levels = [0u32; 3];
        for (slot, p) in levels.iter_mut().zip(popups.iter()) {
            *slot = LEVELS[p.indexOfSelectedItem().max(0) as usize].1;
        }
        drop(popups);
        // Keeps execute bits for files (a script must keep running) and search for folders.
        let mode = fs_core::mode_from_levels(old, levels, is_dir);
        match fs_core::set_permissions(&path, mode) {
            Ok(()) => {}
            Err(fs_core::FsError::PermissionDenied(_)) if !background_mode() => {
                chmod_as_admin(&path, mode)
            }
            Err(e) => self.fail("The permissions couldn't be changed.", &e),
        }
    }

    fn closed(&self) {
        let me = self.retain();
        OPEN.with(|o| o.borrow_mut().retain(|c| !std::ptr::eq(&**c, self)));
        super::util::release_later(me);
    }

    // ----- test hooks -----
    pub fn test_set(&self, field: &str, value: &str) {
        match field {
            "name" => {
                if let Some(f) = self.ivars().name.borrow().as_ref() {
                    f.setStringValue(&ns(value));
                }
                self.apply_name();
            }
            "tags" => {
                if let Some(f) = self.ivars().tags.borrow().as_ref() {
                    f.setStringValue(&ns(value));
                }
                self.apply_tags();
            }
            "comment" => {
                if let Some(f) = self.ivars().comment.borrow().as_ref() {
                    f.setStringValue(&ns(value));
                }
                self.apply_comment();
            }
            "hideext" => {
                if let Some(b) = self.ivars().hide_ext.borrow().as_ref() {
                    b.setState(if value == "1" { 1 } else { 0 });
                }
                self.apply_hide_ext();
            }
            "everyone" => {
                if let Some(p) = self.ivars().perms.borrow().get(2) {
                    p.selectItemWithTitle(&ns(value));
                }
                self.apply_permissions();
            }
            _ => {}
        }
    }

    pub fn test_close(&self) {
        if let Some(w) = self.ivars().window.borrow().as_ref() {
            w.close();
        }
    }
}

fn set_default_app(app: &Path, sample: &Path) {
    let handler = block2::RcBlock::new(|err: *mut objc2_foundation::NSError| {
        if !err.is_null() {
            // SAFETY: AppKit passes a valid NSError when non-null.
            let msg = unsafe { (*err).localizedDescription() }.to_string();
            dispatch2::DispatchQueue::main().exec_async(move || {
                super::util::show_error("The default app couldn't be changed.", &msg)
            });
        }
    });
    NSWorkspace::sharedWorkspace()
        .setDefaultApplicationAtURL_toOpenContentTypeOfFileAtURL_completionHandler(
            &file_url(app),
            &file_url(sample),
            Some(&handler),
        );
}

/// Retry a chmod with the standard macOS administrator prompt.
fn chmod_as_admin(path: &Path, mode: u32) {
    let shell_path = format!("'{}'", path.to_string_lossy().replace('\'', r"'\''"));
    let cmd = format!("/bin/chmod {:o} {shell_path}", mode & 0o7777);
    let script = format!(
        "do shell script \"{}\" with administrator privileges",
        cmd.replace('\\', "\\\\").replace('"', "\\\"")
    );
    let ok = std::process::Command::new("/usr/bin/osascript")
        .args(["-e", &script])
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        super::util::show_error(
            "The permissions couldn't be changed.",
            "Administrator authorization was cancelled or failed.",
        );
    }
}
