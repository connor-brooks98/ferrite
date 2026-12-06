//! Settings choices without any UI: where new windows open, the quick-search shortcut, which
//! sidebar items show, and the first scan's progress text.

use std::path::{Path, PathBuf};

/// Where new windows (launch, ⌘N, clicking the Dock icon) open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewWindowAt {
    Home,
    Desktop,
    Documents,
    /// The folder you were last in (in any window).
    Last,
}

impl NewWindowAt {
    pub const ALL: [NewWindowAt; 4] =
        [NewWindowAt::Home, NewWindowAt::Desktop, NewWindowAt::Documents, NewWindowAt::Last];

    pub fn key(self) -> &'static str {
        match self {
            NewWindowAt::Home => "home",
            NewWindowAt::Desktop => "desktop",
            NewWindowAt::Documents => "documents",
            NewWindowAt::Last => "last",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            NewWindowAt::Home => "Home",
            NewWindowAt::Desktop => "Desktop",
            NewWindowAt::Documents => "Documents",
            NewWindowAt::Last => "The last folder you were in",
        }
    }

    /// Anything unknown means Home.
    pub fn from_key(s: &str) -> NewWindowAt {
        NewWindowAt::ALL.into_iter().find(|w| w.key() == s).unwrap_or(NewWindowAt::Home)
    }

    /// The folder to open. A folder that no longer exists falls back to Home.
    pub fn folder(self, home: &Path, last: Option<&Path>) -> PathBuf {
        let want = match self {
            NewWindowAt::Home => home.to_path_buf(),
            NewWindowAt::Desktop => home.join("Desktop"),
            NewWindowAt::Documents => home.join("Documents"),
            NewWindowAt::Last => last.map_or_else(|| home.to_path_buf(), Path::to_path_buf),
        };
        if want.is_dir() { want } else { home.to_path_buf() }
    }
}

/// The quick-search shortcut. Carbon modifier bits: ⌘ 1<<8, ⇧ 1<<9, ⌥ 1<<11, ⌃ 1<<12.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hotkey {
    pub key: &'static str,
    pub title: &'static str,
    /// (virtual key code, Carbon modifiers); None: no shortcut.
    pub combo: Option<(u32, u32)>,
}

const SPACE: u32 = 49;
const SHIFT: u32 = 1 << 9;
const OPTION: u32 = 1 << 11;
const CONTROL: u32 = 1 << 12;

impl Hotkey {
    pub const ALL: [Hotkey; 4] = [
        Hotkey { key: "option-space", title: "⌥Space", combo: Some((SPACE, OPTION)) },
        Hotkey { key: "control-option-space", title: "⌃⌥Space", combo: Some((SPACE, CONTROL | OPTION)) },
        Hotkey { key: "shift-option-space", title: "⇧⌥Space", combo: Some((SPACE, SHIFT | OPTION)) },
        Hotkey { key: "off", title: "Off", combo: None },
    ];

    /// Anything unknown means the default, ⌥Space.
    pub fn from_key(s: &str) -> Hotkey {
        Hotkey::ALL.into_iter().find(|h| h.key == s).unwrap_or(Hotkey::ALL[0])
    }
}

/// Which optional sidebar items show (all of them by default).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SidebarShow {
    pub recents: bool,
    pub airdrop: bool,
    pub icloud: bool,
    pub cloud_drives: bool,
    pub trash: bool,
    pub saved_searches: bool,
    pub tools: bool,
    pub tags: bool,
}

impl Default for SidebarShow {
    fn default() -> Self {
        SidebarShow {
            recents: true,
            airdrop: true,
            icloud: true,
            cloud_drives: true,
            trash: true,
            saved_searches: true,
            tools: true,
            tags: true,
        }
    }
}

impl SidebarShow {
    /// (saved key, checkbox title), in the order Settings lists them.
    pub const ITEMS: [(&'static str, &'static str); 8] = [
        ("recents", "Recents"),
        ("airdrop", "AirDrop"),
        ("icloud", "iCloud Drive"),
        ("cloud", "Cloud drives (Google Drive, OneDrive, Dropbox…)"),
        ("trash", "Trash"),
        ("saved", "Saved Searches"),
        ("tools", "Tools"),
        ("tags", "Tags"),
    ];

    fn slot(&mut self, key: &str) -> Option<&mut bool> {
        Some(match key {
            "recents" => &mut self.recents,
            "airdrop" => &mut self.airdrop,
            "icloud" => &mut self.icloud,
            "cloud" => &mut self.cloud_drives,
            "trash" => &mut self.trash,
            "saved" => &mut self.saved_searches,
            "tools" => &mut self.tools,
            "tags" => &mut self.tags,
            _ => return None,
        })
    }

    pub fn get(&self, key: &str) -> bool {
        let mut c = *self;
        c.slot(key).is_none_or(|v| *v)
    }

    pub fn set(&mut self, key: &str, on: bool) {
        if let Some(v) = self.slot(key) {
            *v = on;
        }
    }

    /// Saved as the list of hidden items, so items added later show by default.
    pub fn from_hidden(hidden: &[String]) -> SidebarShow {
        let mut s = SidebarShow::default();
        for h in hidden {
            s.set(h, false);
        }
        s
    }

    pub fn hidden_keys(&self) -> Vec<&'static str> {
        SidebarShow::ITEMS.iter().map(|(k, _)| *k).filter(|k| !self.get(k)).collect()
    }
}

/// The first scan's progress: (fraction done, status text). `estimate` is the number of items
/// on the disk (from the file system's count of used inodes); the fraction stops at 99% until
/// the scan really ends, since the estimate counts a few folders the scan skips.
pub fn scan_progress(scanned: u64, estimate: Option<u64>, elapsed_secs: f64) -> (Option<f64>, String) {
    let Some(est) = estimate.filter(|e| *e > 0) else {
        return (None, format!("Indexing… {} items", group(scanned)));
    };
    let frac = (scanned as f64 / est as f64).clamp(0.0, 0.99);
    let left = est.saturating_sub(scanned);
    let mut text = format!("Indexing your disk: {}% scanned", (frac * 100.0).floor() as u64);
    if left > 0 {
        text.push_str(&format!(", about {} items left", round_count(left)));
    }
    // A time estimate only once the rate has settled.
    if elapsed_secs >= 15.0 && scanned > 0 && left > 0 {
        let secs = left as f64 / (scanned as f64 / elapsed_secs);
        text.push_str(&format!(" ({})", time_left(secs)));
    }
    (Some(frac), text)
}

/// "4.9 million", "830,000", "12,345".
fn round_count(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1} million", n as f64 / 1e6)
    } else if n >= 100_000 {
        group(n / 10_000 * 10_000)
    } else {
        group(n)
    }
}

fn time_left(secs: f64) -> String {
    let m = ((secs / 60.0).round() as u64).max(1);
    if secs < 60.0 {
        "less than a minute left".into()
    } else if m < 60 {
        format!("about {m} min left")
    } else {
        format!("about {} h {} min left", m / 60, m % 60)
    }
}

pub fn group(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}
