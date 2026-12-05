//! Gallery view: a large preview (the preview pane's renderers, Quick Look as the fallback), a
//! metadata panel, and a filmstrip (the icon view in strip mode). ← → step through items.

use super::cell_render::{format_date, format_size, icon_for, kind_name};
use super::content::{ContentCallbacks, ContentView};
use super::icon_view::IconController;
use super::preview_pane::PreviewArea;
use super::util::{display_name, ns};
use fs_core::{Entry, read_tags};
use objc2::rc::Retained;
use objc2_app_kit::{
    NSColor, NSFont, NSLayoutConstraint, NSStackView, NSTextField,
    NSUserInterfaceLayoutOrientation, NSView,
};
use objc2_foundation::{MainThreadMarker, NSArray};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::Arc;

pub struct GalleryView {
    container: Retained<NSView>,
    preview: Rc<PreviewArea>,
    /// The item the preview shows (re-showing the same item doesn't render it again).
    previewing: RefCell<Option<PathBuf>>,
    info: Retained<NSStackView>,
    strip: Retained<IconController>,
    entries: RefCell<Arc<Vec<Entry>>>,
    on_selection: Box<dyn Fn()>,
}

impl GalleryView {
    pub fn new(mtm: MainThreadMarker, callbacks: ContentCallbacks) -> Rc<Self> {
        Rc::new_cyclic(|me: &Weak<GalleryView>| {
            let me = me.clone();
            let ContentCallbacks {
                open,
                sort,
                selection_changed,
                drop,
                rename,
            } = callbacks;
            let strip = IconController::new_strip(
                mtm,
                ContentCallbacks {
                    open,
                    sort,
                    drop,
                    rename,
                    selection_changed: Box::new(move || {
                        if let Some(g) = me.upgrade() {
                            g.update_preview();
                            (g.on_selection)();
                        }
                    }),
                },
            );
            let preview = PreviewArea::new(mtm, true);
            let pv = preview.view();
            let info = NSStackView::new(mtm);
            info.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
            info.setAlignment(objc2_app_kit::NSLayoutAttribute::Leading);
            info.setSpacing(6.0);

            let container = NSView::new(mtm);
            let sv = strip.view();
            let views: [&NSView; 3] = [&pv, &info, &sv];
            for v in views {
                v.setTranslatesAutoresizingMaskIntoConstraints(false);
                container.addSubview(v);
            }
            // The window's content runs under the toolbar; start below it.
            let top = container.safeAreaLayoutGuide().topAnchor();
            NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&[
                // filmstrip along the bottom
                sv.leadingAnchor()
                    .constraintEqualToAnchor(&container.leadingAnchor()),
                sv.trailingAnchor()
                    .constraintEqualToAnchor(&container.trailingAnchor()),
                sv.bottomAnchor()
                    .constraintEqualToAnchor(&container.bottomAnchor()),
                sv.heightAnchor().constraintEqualToConstant(84.0),
                // info panel on the right
                info.topAnchor()
                    .constraintEqualToAnchor_constant(&top, 16.0),
                info.trailingAnchor()
                    .constraintEqualToAnchor_constant(&container.trailingAnchor(), -16.0),
                info.widthAnchor().constraintEqualToConstant(220.0),
                // preview fills the rest
                pv.topAnchor().constraintEqualToAnchor_constant(&top, 8.0),
                pv.leadingAnchor()
                    .constraintEqualToAnchor_constant(&container.leadingAnchor(), 8.0),
                pv.trailingAnchor()
                    .constraintEqualToAnchor_constant(&info.leadingAnchor(), -16.0),
                pv.bottomAnchor()
                    .constraintEqualToAnchor_constant(&sv.topAnchor(), -8.0),
            ]));
            GalleryView {
                container,
                preview,
                previewing: RefCell::new(None),
                info,
                strip,
                entries: RefCell::new(Arc::new(Vec::new())),
                on_selection: selection_changed,
            }
        })
    }

    /// The window left the gallery: drop the preview (it is rendered again on return).
    pub fn release_preview(&self) {
        self.preview.clear();
        *self.previewing.borrow_mut() = None;
    }

    /// Test driver: the renderer that drew the current preview ("" while none).
    pub fn test_renderer(&self) -> String {
        self.preview.renderer()
    }

    fn selected_entry(&self) -> Option<Entry> {
        let sel = self.strip.selection();
        let first = sel.first()?;
        self.entries
            .borrow()
            .iter()
            .find(|e| &e.path == first)
            .cloned()
    }

    /// Show the selected item: its preview (or, for cloud-only files, the icon) and facts.
    fn update_preview(&self) {
        let mtm = MainThreadMarker::new().expect("main");
        for v in self.info.arrangedSubviews().iter() {
            self.info.removeArrangedSubview(&v);
            v.removeFromSuperview();
        }
        let Some(e) = self.selected_entry() else {
            self.preview.clear();
            *self.previewing.borrow_mut() = None;
            return;
        };
        let same = self.previewing.borrow().as_ref() == Some(&e.path);
        if e.flags.is_dataless() {
            // Never download a cloud-only file just to preview it.
            self.preview.show_icon(&icon_for(&e, 256.0));
        } else if !same || !(self.preview.has_content() || self.preview.is_rendering()) {
            self.preview.render(e.path.clone(), None, |_| {});
        }
        *self.previewing.borrow_mut() = Some(e.path.clone());
        let add = |text: &str, bold: bool, secondary: bool| {
            let l = NSTextField::wrappingLabelWithString(&ns(text), mtm);
            let font = if bold {
                NSFont::boldSystemFontOfSize(14.0)
            } else {
                NSFont::systemFontOfSize(12.0)
            };
            l.setFont(Some(&font));
            if secondary {
                l.setTextColor(Some(&NSColor::secondaryLabelColor()));
            }
            l.setPreferredMaxLayoutWidth(220.0);
            self.info.addArrangedSubview(&l);
        };
        add(&display_name(&e.path), true, false);
        add(
            &format!("{} — {}", kind_name(&e), format_size(&e)),
            false,
            true,
        );
        if e.flags.is_dataless() {
            add("Stored in iCloud", false, true);
        }
        add("Information", true, false);
        add(&format!("Created  {}", format_date(e.created)), false, true);
        add(
            &format!("Modified  {}", format_date(e.modified)),
            false,
            true,
        );
        let tags = read_tags(&e.path);
        if !tags.is_empty() {
            add(
                &format!(
                    "Tags  {}",
                    tags.iter()
                        .map(|t| t.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                false,
                true,
            );
        }
    }
}

impl ContentView for GalleryView {
    fn view(&self) -> Retained<NSView> {
        self.container.clone()
    }

    fn show(&self, entries: Arc<Vec<Entry>>, show_hidden: bool) {
        *self.entries.borrow_mut() = entries.clone();
        self.strip.show(entries.clone(), show_hidden);
        // Like Finder, the gallery always shows something: select the first item if none.
        if self.strip.selection().is_empty()
            && let Some(first) = entries.first()
        {
            self.strip.select(std::slice::from_ref(&first.path));
        }
        self.update_preview();
    }

    fn selection(&self) -> Vec<PathBuf> {
        self.strip.selection()
    }

    fn select(&self, paths: &[PathBuf]) {
        self.strip.select(paths);
        self.update_preview();
    }

    fn focus(&self) {
        self.strip.focus();
    }

    fn context_click(&self) -> bool {
        self.strip.context_click()
    }

    fn set_menu(&self, menu: &objc2_app_kit::NSMenu) {
        self.strip.set_menu(menu);
    }

    fn begin_rename(&self, _path: &std::path::Path) -> bool {
        false
    }
}
