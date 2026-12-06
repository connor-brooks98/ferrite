//! Updates from GitHub Releases: check for a newer Ferrite, download its DMG, check it, and put
//! it in place of the running app, then relaunch.
//!
//! Nothing is replaced until the new app has passed every check: the DMG's SHA-256 matches the
//! one GitHub publishes, and the app inside is signed by Ferrite's Developer ID team, notarized
//! by Apple, and is the version the release says. The old app goes to the Trash (it can be put
//! back), and comes back if the new one can't be moved in.
//!
//! Test runs (FERRITE_BACKGROUND=1) use stand-ins and never touch the real app or relaunch:
//! `FERRITE_UPDATE_FEED` (a JSON file in place of GitHub), `FERRITE_UPDATE_TARGET` (the app to
//! replace), `FERRITE_UPDATE_CURRENT` (the version to pretend to be), `FERRITE_CASKROOM`.

use super::util::{background_mode, test_override};
use crate::model::{InstallWay, Release, Version, install_way, parse_release};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::Command;

const FEED: &str = "https://api.github.com/repos/connor-brooks98/ferrite/releases/latest";
/// Ferrite's Developer ID team: an update signed by anyone else is refused.
const TEAM_ID: &str = "MA6AYT99PS";
const BUNDLE_ID: &str = "com.ferrite.Ferrite";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Idle,
    Checking,
    UpToDate(Version),
    Available(Release),
    /// Downloading and checking (or installing) this release.
    Working(Release, &'static str),
    /// Replaced; relaunching (test runs stop here).
    Installed(Version),
    /// The DMG was downloaded, checked and opened for the user to drag across.
    DmgOpened(Version),
    Failed(String),
}

thread_local! {
    static STATUS: RefCell<Status> = const { RefCell::new(Status::Idle) };
}

pub fn status() -> Status {
    STATUS.with(|s| s.borrow().clone())
}

fn set(s: Status) {
    STATUS.with(|x| *x.borrow_mut() = s);
    super::settings::refresh_updates();
}

pub fn busy() -> bool {
    matches!(status(), Status::Checking | Status::Working(..))
}

/// The version this app counts as (test runs may pretend to be older).
pub fn current() -> Version {
    std::env::var("FERRITE_UPDATE_CURRENT")
        .ok()
        .filter(|_| background_mode())
        .and_then(|v| Version::parse(&v))
        .unwrap_or_else(Version::current)
}

/// The running Ferrite.app (or the test stand-in).
pub fn bundle_path() -> PathBuf {
    test_override("FERRITE_UPDATE_TARGET").unwrap_or_else(|| {
        PathBuf::from(objc2_foundation::NSBundle::mainBundle().bundlePath().to_string())
    })
}

/// Whether Homebrew installed Ferrite (its Caskroom has a `ferrite` folder).
pub fn installed_by_homebrew() -> bool {
    let roots = match test_override("FERRITE_CASKROOM") {
        Some(r) => vec![r],
        None if background_mode() => Vec::new(),
        None => vec!["/opt/homebrew/Caskroom".into(), "/usr/local/Caskroom".into()],
    };
    roots.iter().any(|r| r.join("ferrite").is_dir())
}

pub fn way() -> InstallWay {
    let b = bundle_path();
    let writable = b.parent().is_some_and(|d| {
        let c = std::ffi::CString::new(d.as_os_str().as_encoded_bytes()).unwrap_or_default();
        // SAFETY: a valid NUL-terminated path.
        unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
    });
    install_way(&b, installed_by_homebrew(), writable)
}

// ---------- checking ----------

/// Check for a newer release in the background. `automatic`: the daily check, which shows
/// Settings › Updates when it finds a version it hasn't shown before.
pub fn check(automatic: bool) {
    if busy() {
        return;
    }
    set(Status::Checking);
    super::content::in_background(fetch_latest, move |r| {
        super::prefs::save_last_update_check(super::disk_tools::now_unix());
        let s = match r {
            Ok(rel) if rel.version > current() => Status::Available(rel),
            Ok(_) => Status::UpToDate(current()),
            Err(e) => Status::Failed(e),
        };
        let show = automatic
            && matches!(&s, Status::Available(r) if super::prefs::load_update_shown() != r.version.to_string());
        if let (true, Status::Available(r)) = (show, &s) {
            super::prefs::save_update_shown(&r.version.to_string());
        }
        set(s);
        if show && !background_mode() {
            super::settings::show_updates(objc2_foundation::MainThreadMarker::new().expect("main"));
        }
    });
}

/// The daily check, if it's on and due (called at launch; never in test runs unless a feed is
/// given).
pub fn check_if_due() {
    let test_feed = test_override("FERRITE_UPDATE_FEED").is_some();
    if (background_mode() && !test_feed) || !super::prefs::load_auto_update_check() {
        return;
    }
    if crate::model::check_due(super::prefs::load_last_update_check(), super::disk_tools::now_unix()) {
        check(true);
    }
}

fn feed() -> (String, bool) {
    match test_override("FERRITE_UPDATE_FEED") {
        Some(p) => (format!("file://{}", p.display()), true),
        None => (FEED.into(), false),
    }
}

fn user_agent() -> String {
    format!("Ferrite/{}", Version::current())
}

pub fn fetch_latest() -> Result<Release, String> {
    let (url, test) = feed();
    let out = Command::new("/usr/bin/curl")
        .args(["-fsSL", "--max-time", "30", "--proto", "=https,file", "-A"])
        .arg(user_agent())
        .args(["-H", "Accept: application/vnd.github+json"])
        .arg(&url)
        .output()
        .map_err(|e| format!("Couldn't run curl: {e}"))?;
    if !out.status.success() {
        return Err("Couldn't reach GitHub. Check your internet connection and try again.".into());
    }
    parse_release(&String::from_utf8_lossy(&out.stdout), test)
}

// ---------- installing ----------

/// Install `rel` the way this copy allows: replace and relaunch, or open the checked DMG.
/// (Homebrew installs are upgraded with `brew`, so this does nothing for them.)
pub fn install(rel: Release) {
    if busy() {
        return;
    }
    let way = way();
    if way == InstallWay::Homebrew {
        return;
    }
    set(Status::Working(rel.clone(), "Downloading and checking"));
    let target = bundle_path();
    let r2 = rel.clone();
    let w2 = way.clone();
    super::content::in_background(
        move || -> Result<PathBuf, String> {
            match w2 {
                InstallWay::Replace => prepare(&r2),
                _ => download(&r2, &work_dir()?),
            }
        },
        move |r| match (r, way) {
            (Err(e), _) => set(Status::Failed(e)),
            (Ok(dmg), InstallWay::OpenDmg(_)) => {
                if !background_mode() {
                    let _ = Command::new("/usr/bin/open").arg(&dmg).spawn();
                }
                set(Status::DmgOpened(rel.version));
            }
            (Ok(staged), _) => {
                set(Status::Working(rel.clone(), "Installing"));
                match swap(&staged, &target) {
                    Ok(()) => {
                        set(Status::Installed(rel.version));
                        relaunch(&target);
                    }
                    Err(e) => set(Status::Failed(e)),
                }
            }
        },
    );
}

fn work_dir() -> Result<PathBuf, String> {
    let d = std::env::temp_dir().join(format!("ferrite-update-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).map_err(|e| format!("Couldn't make a download folder: {e}"))?;
    Ok(d)
}

/// Download the DMG into `dir` and check its SHA-256.
fn download(rel: &Release, dir: &Path) -> Result<PathBuf, String> {
    let dmg = dir.join(format!("Ferrite-{}.dmg", rel.version));
    let ok = Command::new("/usr/bin/curl")
        .args(["-fsSL", "--max-time", "600", "--proto", "=https,file", "-A"])
        .arg(user_agent())
        .arg("-o")
        .arg(&dmg)
        .arg(&rel.dmg_url)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        return Err("The download didn't finish. Try again.".into());
    }
    let out = Command::new("/usr/bin/shasum")
        .args(["-a", "256"])
        .arg(&dmg)
        .output()
        .map_err(|e| format!("Couldn't check the download: {e}"))?;
    let got = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if got != rel.dmg_sha256 {
        let _ = std::fs::remove_file(&dmg);
        return Err("The download doesn't match the checksum GitHub published, so it wasn't installed.".into());
    }
    Ok(dmg)
}

/// Download, check, and copy the new app out of the DMG. Returns the checked app, ready to move.
fn prepare(rel: &Release) -> Result<PathBuf, String> {
    let dir = work_dir()?;
    let dmg = download(rel, &dir)?;
    let mnt = dir.join("mnt");
    let attached = Command::new("/usr/bin/hdiutil")
        .args(["attach", "-nobrowse", "-readonly", "-noautoopen", "-quiet", "-mountpoint"])
        .arg(&mnt)
        .arg(&dmg)
        .status()
        .is_ok_and(|s| s.success());
    if !attached {
        return Err("Couldn't open the downloaded disk image.".into());
    }
    let staged = dir.join("Ferrite.app");
    let copied = Command::new("/usr/bin/ditto")
        .arg(mnt.join("Ferrite.app"))
        .arg(&staged)
        .status()
        .is_ok_and(|s| s.success());
    detach(&mnt);
    if !copied {
        return Err("The disk image doesn't hold Ferrite.app.".into());
    }
    verify(&staged, rel.version)?;
    Ok(staged)
}

fn detach(mnt: &Path) {
    let ok = Command::new("/usr/bin/hdiutil")
        .args(["detach", "-quiet"])
        .arg(mnt)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        let _ = Command::new("/usr/bin/hdiutil")
            .args(["detach", "-quiet", "-force"])
            .arg(mnt)
            .status();
    }
}

/// The new app must be Ferrite, signed by Ferrite's team, notarized, and the promised version.
fn verify(app: &Path, version: Version) -> Result<(), String> {
    let req = format!(
        "=anchor apple generic and identifier \"{BUNDLE_ID}\" and certificate leaf[subject.OU] = \"{TEAM_ID}\""
    );
    let signed = Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict", "-R"])
        .arg(&req)
        .arg(app)
        .output()
        .is_ok_and(|o| o.status.success());
    if !signed {
        return Err("The download isn't signed by Ferrite's developer, so it wasn't installed.".into());
    }
    let notarized = Command::new("/usr/sbin/spctl")
        .args(["--assess", "--type", "execute"])
        .arg(app)
        .output()
        .is_ok_and(|o| o.status.success());
    if !notarized {
        return Err("Apple hasn't notarized the download, so it wasn't installed.".into());
    }
    let out = Command::new("/usr/bin/plutil")
        .args(["-extract", "CFBundleShortVersionString", "raw", "-o", "-"])
        .arg(app.join("Contents/Info.plist"))
        .output()
        .map_err(|e| format!("Couldn't read the new version: {e}"))?;
    let got = String::from_utf8_lossy(&out.stdout);
    if Version::parse(&got) != Some(version) {
        return Err(format!(
            "The download is version {}, not {version}, so it wasn't installed.",
            got.trim()
        ));
    }
    Ok(())
}

/// Put `staged` where `target` is: the old app goes to the Trash first, and comes back if the
/// new one can't be moved in.
fn swap(staged: &Path, target: &Path) -> Result<(), String> {
    // Test runs trash into their stand-in Trash only, never the real one.
    if background_mode() && super::disk_tools::stand_in_trash().is_none() {
        return Err("Installing is turned off in background test runs without FERRITE_TRASH_DIR.".into());
    }
    let trashed = if target.exists() {
        Some(
            fs_core::trash_item_detailed(target)
                .map_err(|(_, why)| format!("Couldn't move the old Ferrite to the Trash: {why}"))?,
        )
    } else {
        None
    };
    let moved = std::fs::rename(staged, target).is_ok()
        || Command::new("/usr/bin/ditto")
            .arg(staged)
            .arg(target)
            .status()
            .is_ok_and(|s| s.success());
    if moved {
        let _ = std::fs::remove_dir_all(staged.parent().unwrap_or(staged));
        return Ok(());
    }
    let _ = std::fs::remove_dir_all(target);
    if let Some(t) = trashed {
        let _ = std::fs::rename(&t, target);
    }
    Err("Couldn't put the new Ferrite in place. Your current version is unchanged.".into())
}

/// Quit and open the new app once this process has gone. Test runs do neither.
fn relaunch(target: &Path) {
    if background_mode() {
        return;
    }
    let pid = std::process::id().to_string();
    let spawned = Command::new("/bin/sh")
        .args([
            "-c",
            "while kill -0 \"$1\" 2>/dev/null; do sleep 0.2; done; /usr/bin/open \"$2\"",
            "ferrite-relaunch",
        ])
        .arg(&pid)
        .arg(target)
        .spawn();
    if spawned.is_ok() {
        let mtm = objc2_foundation::MainThreadMarker::new().expect("main thread");
        objc2_app_kit::NSApplication::sharedApplication(mtm).terminate(None);
    }
}

/// One line for the test driver.
pub fn test_report() -> String {
    match status() {
        Status::Idle => "idle".into(),
        Status::Checking => "checking".into(),
        Status::UpToDate(v) => format!("uptodate {v}"),
        Status::Available(r) => format!("available {}", r.version),
        Status::Working(r, what) => format!("working {} {what}", r.version),
        Status::Installed(v) => format!("installed {v}"),
        Status::DmgOpened(v) => format!("dmgopened {v}"),
        Status::Failed(e) => format!("failed {e}"),
    }
}
