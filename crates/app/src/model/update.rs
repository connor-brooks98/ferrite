//! The updater's decisions, without any I/O: versions, reading GitHub's "latest release", where
//! the DMG is and its checksum, how an update can be installed, and when to check again.

use std::path::Path;

/// A release version, `major.minor.patch` ("v0.1.2" and "0.1.2" both parse).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u32, pub u32, pub u32);

impl Version {
    pub fn parse(s: &str) -> Option<Version> {
        let s = s.trim().trim_start_matches(['v', 'V']);
        let mut it = s.split('.');
        let mut n = || it.next()?.parse::<u32>().ok();
        let v = Version(n()?, n()?, n().unwrap_or(0));
        Some(v)
    }

    /// The version of the running app.
    pub fn current() -> Version {
        Version::parse(env!("CARGO_PKG_VERSION")).expect("package version")
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// What the updater needs from a GitHub release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    /// Release notes (Markdown, as written on GitHub).
    pub notes: String,
    pub dmg_url: String,
    /// Lower-case hex SHA-256 of the DMG.
    pub dmg_sha256: String,
}

/// Read GitHub's `releases/latest` JSON. The DMG must be named `Ferrite-<version>.dmg`, its
/// URL must be https (or `file:` when `allow_file` — test feeds only), and its SHA-256 must be
/// known: GitHub's asset `digest`, or the checksum line in the release notes.
pub fn parse_release(json: &str, allow_file: bool) -> Result<Release, String> {
    let v: serde_json::Value =
        serde_json::from_str(json).map_err(|_| "GitHub sent something that isn't a release.")?;
    if v["draft"].as_bool() == Some(true) || v["prerelease"].as_bool() == Some(true) {
        return Err("The latest release is a draft or a prerelease.".into());
    }
    let tag = v["tag_name"].as_str().ok_or("The release has no version tag.")?;
    let version = Version::parse(tag).ok_or_else(|| format!("“{tag}” isn't a version."))?;
    let notes = v["body"].as_str().unwrap_or("").replace("\r\n", "\n");
    let want = format!("Ferrite-{version}.dmg");
    let asset = v["assets"]
        .as_array()
        .and_then(|a| a.iter().find(|x| x["name"].as_str() == Some(want.as_str())))
        .ok_or_else(|| format!("The release has no {want}."))?;
    let url = asset["browser_download_url"]
        .as_str()
        .ok_or("The DMG has no download link.")?;
    let ok_url = url.starts_with("https://") || (allow_file && url.starts_with("file://"));
    if !ok_url {
        return Err("The DMG's download link isn't secure (https).".into());
    }
    let sha = asset["digest"]
        .as_str()
        .and_then(|d| d.strip_prefix("sha256:"))
        .map(str::to_string)
        .or_else(|| sha_from_notes(&notes, &want))
        .filter(|s| is_sha256(s))
        .ok_or("The release doesn't say what the DMG's checksum is.")?;
    Ok(Release {
        version,
        notes,
        dmg_url: url.to_string(),
        dmg_sha256: sha.to_ascii_lowercase(),
    })
}

/// The checksum on a release-notes line such as "- `Ferrite-0.1.1.dmg`: `9dd3…`".
fn sha_from_notes(notes: &str, file: &str) -> Option<String> {
    notes
        .lines()
        .filter(|l| l.contains(file))
        .flat_map(|l| l.split(|c: char| !c.is_ascii_hexdigit()))
        .find(|w| w.len() == 64)
        .map(str::to_string)
}

pub fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// How an available update can be installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallWay {
    /// Download, check, and replace the app in place, then relaunch.
    Replace,
    /// Homebrew installed Ferrite: replacing the app behind its back would confuse it.
    Homebrew,
    /// Open the DMG for the user to drag across, and say why.
    OpenDmg(String),
}

/// `bundle`: the running Ferrite.app. `homebrew`: a Ferrite cask is installed. `writable`:
/// the folder holding the app can be written to.
pub fn install_way(bundle: &Path, homebrew: bool, writable: bool) -> InstallWay {
    if homebrew {
        return InstallWay::Homebrew;
    }
    if bundle.extension().is_none_or(|e| e != "app") {
        return InstallWay::OpenDmg("Ferrite isn't running from an app bundle.".into());
    }
    let in_applications = bundle
        .parent()
        .is_some_and(|p| p.components().any(|c| c.as_os_str() == "Applications"));
    if !in_applications {
        return InstallWay::OpenDmg(
            "Ferrite isn't in an Applications folder, so it won't replace this copy.".into(),
        );
    }
    if !writable {
        return InstallWay::OpenDmg(
            "Ferrite can't write to the folder it's in. Drag the new version across instead."
                .into(),
        );
    }
    InstallWay::Replace
}

/// Whether the daily check is due: never checked, a day has passed, or the clock went back.
pub fn check_due(last_unix: i64, now_unix: i64) -> bool {
    last_unix <= 0 || now_unix - last_unix >= 24 * 3600 || now_unix < last_unix
}

/// Light, Dark, or following the system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Appearance {
    Auto,
    Light,
    Dark,
}

impl Appearance {
    pub const ALL: [Appearance; 3] = [Appearance::Auto, Appearance::Light, Appearance::Dark];

    pub fn key(self) -> &'static str {
        match self {
            Appearance::Auto => "auto",
            Appearance::Light => "light",
            Appearance::Dark => "dark",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Appearance::Auto => "Automatic",
            Appearance::Light => "Light",
            Appearance::Dark => "Dark",
        }
    }

    /// Anything unknown follows the system.
    pub fn from_key(s: &str) -> Appearance {
        match s {
            "light" => Appearance::Light,
            "dark" => Appearance::Dark,
            _ => Appearance::Auto,
        }
    }
}
