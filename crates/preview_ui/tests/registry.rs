use preview::{Cancel, Error, Kind, MeshFormat};
use preview_ui::{
    Facts, Prepared, Purpose, Renderer, Request, pick, prepare_guarded, should_deliver,
};
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

fn req(kind: Kind) -> Request {
    Request {
        path: PathBuf::from("/nonexistent"),
        kind,
        purpose: Purpose::Pane,
        size: (100.0, 100.0),
        dark: false,
    }
}

struct Panics;
impl Renderer for Panics {
    fn name(&self) -> &'static str {
        "panics"
    }
    fn supports(&self, _: &Kind, _: Purpose) -> bool {
        true
    }
    fn prepare(&self, _: &Request, _: &Cancel) -> Result<Box<dyn Prepared>, Error> {
        panic!("boom")
    }
}

struct Nothing;
impl Prepared for Nothing {
    fn facts(&self) -> Facts {
        Facts(vec![])
    }
    fn into_view(
        self: Box<Self>,
        _: objc2_foundation::MainThreadMarker,
    ) -> objc2::rc::Retained<objc2_app_kit::NSView> {
        unreachable!("logic-only test")
    }
}
struct Ok_;
impl Renderer for Ok_ {
    fn name(&self) -> &'static str {
        "ok"
    }
    fn supports(&self, _: &Kind, _: Purpose) -> bool {
        true
    }
    fn prepare(&self, _: &Request, _: &Cancel) -> Result<Box<dyn Prepared>, Error> {
        Ok(Box::new(Nothing))
    }
}

#[test]
fn pick_routes_by_kind() {
    assert_eq!(pick(&Kind::Markdown, Purpose::Pane).name(), "markdown");
    assert_eq!(
        pick(&Kind::Mesh(MeshFormat::Stl), Purpose::Viewer).name(),
        "scene"
    );
    assert_eq!(pick(&Kind::Binary, Purpose::Pane).name(), "quicklook");
}

#[test]
fn panic_becomes_failed() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let r = prepare_guarded(
        &Panics,
        &req(Kind::Binary),
        &Arc::new(AtomicBool::new(false)),
    );
    std::panic::set_hook(prev);
    assert_eq!(r.err().as_deref(), Some("Can't preview this file"));
}

#[test]
fn cancel_suppresses_done() {
    let cancel: Cancel = Arc::new(AtomicBool::new(true));
    let r = prepare_guarded(&Ok_, &req(Kind::Binary), &cancel);
    assert!(!should_deliver(&r, &cancel));
    let live: Cancel = Arc::new(AtomicBool::new(false));
    let r = prepare_guarded(&Ok_, &req(Kind::Binary), &live);
    assert!(should_deliver(&r, &live));
    live.store(true, Ordering::Relaxed);
    assert!(!should_deliver(&r, &live));
}

static CALLED: AtomicBool = AtomicBool::new(false);
struct Records;
impl Renderer for Records {
    fn name(&self) -> &'static str {
        "records"
    }
    fn supports(&self, _: &Kind, _: Purpose) -> bool {
        true
    }
    fn prepare(&self, _: &Request, _: &Cancel) -> Result<Box<dyn Prepared>, Error> {
        CALLED.store(true, Ordering::Relaxed);
        Ok(Box::new(Nothing))
    }
}

#[test]
fn already_cancelled_skips_prepare() {
    let cancel: Cancel = Arc::new(AtomicBool::new(true));
    let r = prepare_guarded(&Records, &req(Kind::Binary), &cancel);
    assert_eq!(r.err().as_deref(), Some(""));
    assert!(!CALLED.load(Ordering::Relaxed));
}

#[test]
fn apple_renderers_registered() {
    for (kind, name) in [
        (Kind::Image, "image"),
        (Kind::Svg, "svg"),
        (Kind::Pdf, "pdf"),
        (Kind::Office, "office"),
        (Kind::Media, "media"),
        (Kind::IWork, "quicklook"),
        (Kind::RichText, "quicklook"),
    ] {
        for purpose in [Purpose::Pane, Purpose::Viewer] {
            assert_eq!(pick(&kind, purpose).name(), name, "{kind:?}");
        }
    }
}

#[test]
fn only_regular_files_and_folders_are_openable() {
    let d = tempfile::tempdir().unwrap();
    let file = d.path().join("f.txt");
    std::fs::write(&file, "x").unwrap();
    let fifo = d.path().join("pipe");
    assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
    let link_to_file = d.path().join("lf");
    std::os::unix::fs::symlink(&file, &link_to_file).unwrap();
    let link_to_fifo = d.path().join("lp");
    std::os::unix::fs::symlink(&fifo, &link_to_fifo).unwrap();
    let broken = d.path().join("broken");
    std::os::unix::fs::symlink(d.path().join("missing"), &broken).unwrap();
    assert!(preview_ui::openable(&file));
    assert!(preview_ui::openable(d.path()));
    assert!(preview_ui::openable(&link_to_file));
    assert!(!preview_ui::openable(&fifo));
    assert!(!preview_ui::openable(&link_to_fifo));
    assert!(!preview_ui::openable(&broken));
    assert!(!preview_ui::openable(std::path::Path::new("/dev/null")));
}
