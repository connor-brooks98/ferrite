//! Free Up Space: categories of things that can usually go, each item with a reason. "Safe to
//! clear" categories come ticked (except Rust build folders and duplicates, which you pick); "your call"
//! categories never do.

use crate::checklist::{Checklist, Group, Item};
use crate::dupes::{DupGroup, default_keep};
use crate::walk::{Found, WalkOptions, found_at, walk_files};
use fs_core::{EntryFlags, Kind};
use index::{Columns, Index, lookup, path_of, stamp_to_unix};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

const DAY: i64 = 86_400;
const MB: u64 = 1_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Category {
    Installers,
    DevCaches,
    Duplicates,
    RustTargets,
    LargeOld,
    OldDownloads,
    Screenshots,
    UnusedApps,
}

impl Category {
    /// In display (and claiming) order.
    pub const ALL: [Category; 8] = [
        Category::Installers,
        Category::DevCaches,
        Category::Duplicates,
        Category::RustTargets,
        Category::LargeOld,
        Category::OldDownloads,
        Category::Screenshots,
        Category::UnusedApps,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Category::Installers => "Old installers",
            Category::DevCaches => "Developer caches",
            Category::Duplicates => "Duplicates",
            Category::RustTargets => "Rust build folders",
            Category::LargeOld => "Large old files",
            Category::OldDownloads => "Old downloads",
            Category::Screenshots => "Old screenshots & recordings",
            Category::UnusedApps => "Unused apps",
        }
    }

    pub fn safe(self) -> bool {
        matches!(
            self,
            Category::Installers
                | Category::DevCaches
                | Category::Duplicates
                | Category::RustTargets
        )
    }

    pub fn default_on(self) -> bool {
        // Rust build folders are opt-in per item; duplicates are the user's pick (owner decision).
        self.safe() && !matches!(self, Category::RustTargets | Category::Duplicates)
    }

    pub fn note(self) -> &'static str {
        match self {
            Category::RustTargets => "Safe to clear: rebuilt by cargo when needed (tick the ones you want)",
            Category::DevCaches => "Safe to clear: rebuilt or downloaded again when needed",
            Category::Duplicates => "Safe to clear: one copy of each file is kept (tick the copies you want gone)",
            c if c.safe() => "Safe to clear",
            _ => "Your call: not ticked",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub found: Found,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct Rules {
    pub home: PathBuf,
    pub apps_dir: PathBuf,
    pub downloads: PathBuf,
    pub now_unix: i64,
}

/// Fixed developer cache locations (relative to Home) and why they're safe.
pub(crate) const DEV_CACHES: &[(&str, &str)] = &[
    ("Library/Developer/CoreSimulator/Caches", "Simulator caches; rebuilt when needed"),
    ("Library/Caches/Homebrew", "Homebrew downloads; fetched again when needed"),
    ("Library/Caches/pip", "pip downloads; fetched again when needed"),
    ("Library/Caches/Yarn", "Yarn cache; fetched again when needed"),
    ("Library/Caches/CocoaPods", "CocoaPods cache; fetched again when needed"),
    (".npm/_cacache", "npm cache; fetched again when needed"),
    (".cargo/registry/cache", "Downloaded Rust crates; fetched again when needed"),
];
/// Folders whose children are listed one by one.
pub(crate) const DEV_CACHE_PARENTS: &[(&str, &str)] = &[
    ("Library/Developer/Xcode/DerivedData", "Xcode build data; rebuilt on the next build"),
    (
        "Library/Developer/Xcode/iOS DeviceSupport",
        "Device debug files; copied again when the device connects",
    ),
];

fn days_ago(now: i64, t: Option<i64>) -> Option<i64> {
    t.map(|t| (now - t) / DAY)
}

pub(crate) fn plural(n: i64, unit: &str) -> String {
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

fn app_stem(name: &str) -> String {
    index::fold(name.strip_suffix(".app").unwrap_or(name))
}

/// Is the folded file name `f` an installer or archive of the app `stem`? After the app's name
/// only separators and a version may follow ("rectangle-0.75.zip", "Foo.dmg", "foo v2.pkg"), so
/// "safari-bookmarks.zip" isn't taken for Safari.
fn names_app_installer(f: &str, stem: &str) -> bool {
    let Some(rest) = f.strip_prefix(stem) else {
        return false;
    };
    let rest = rest.rsplit_once('.').map_or(rest, |(r, _)| r); // drop the extension
    let rest = rest.trim_start_matches([' ', '-', '_', '.']);
    let mut c = rest.chars();
    match c.next() {
        None => true,
        Some(d) if d.is_ascii_digit() => true,
        Some('v') => c.next().is_some_and(|d| d.is_ascii_digit()),
        _ => false,
    }
}

/// Run the rules that only need the index. Also returns the apps found in `apps_dir` (for
/// `unused_apps`, which needs Spotlight).
pub fn index_phase<C: Columns>(
    idx: &Index<C>,
    r: &Rules,
    cancel: &AtomicBool,
) -> (Vec<(Category, Vec<Candidate>)>, Vec<Found>) {
    // Apps (also used to spot installers for apps that are already installed).
    let mut apps = Vec::new();
    walk_files(
        idx,
        &WalkOptions {
            scope: Some(r.apps_dir.clone()),
            ..Default::default()
        },
        cancel,
        |l| l.kind == Kind::Application && l.flags.is_package(),
        |f| apps.push(f),
    );
    apps.sort_by(|a, b| a.path.cmp(&b.path));
    let app_names: Vec<(String, String)> = apps
        .iter()
        .map(|a| (app_stem(&a.name), a.name.trim_end_matches(".app").to_string()))
        .filter(|(s, _)| s.len() >= 3)
        .collect();
    let installed = |name: &str| -> Option<String> {
        let f = index::fold(name);
        app_names
            .iter()
            .filter(|(stem, _)| names_app_installer(&f, stem))
            .max_by_key(|(stem, _)| stem.len())
            .map(|(_, display)| display.clone())
    };

    let now = r.now_unix;
    let mut installers = Vec::new();
    let mut large_old = Vec::new();
    let mut old_downloads = Vec::new();
    let mut shots = Vec::new();
    // Home is walked with a narrow filter (a path is built only for possible matches);
    // Downloads, where every old file counts, gets its own walk.
    let shot_name = |n: &str| {
        ["Screenshot ", "Screen Shot ", "Screen Recording "]
            .iter()
            .any(|p| n.starts_with(p))
    };
    let home_walk = WalkOptions {
        scope: Some(r.home.clone()),
        excluded: vec![r.home.join("Library"), r.home.join(".Trash"), r.downloads.clone()],
        include_hidden: false,
        ..Default::default()
    };
    let downloads_walk = WalkOptions {
        scope: Some(r.downloads.clone()),
        include_hidden: false,
        ..Default::default()
    };
    let mut handle = |f: Found| {
            let age = days_ago(now, f.touched_unix()).unwrap_or(0);
            let is_zip = f.kind == Kind::Archive && index::fold(&f.name).ends_with(".zip");
            if (f.kind == Kind::Installer || is_zip) && age >= 7 {
                if let Some(app) = installed(&f.name) {
                    installers.push(Candidate {
                        reason: format!("{app} is already installed"),
                        found: f,
                    });
                    return;
                }
                if f.kind == Kind::Installer {
                    installers.push(Candidate {
                        reason: format!("Installer, untouched for {}", plural(age, "day")),
                        found: f,
                    });
                    return;
                }
            }
            if f.alloc >= 500 * MB && age >= 365 {
                large_old.push(Candidate {
                    reason: format!("Not changed for {}", plural(age / 365, "year")),
                    found: f.clone(),
                });
            }
            if f.path.starts_with(&r.downloads) && age >= 90 {
                old_downloads.push(Candidate {
                    reason: format!("Downloaded or changed {} ago", plural(age, "day")),
                    found: f.clone(),
                });
            }
            let shot = shot_name(&f.name);
            if shot && matches!(f.kind, Kind::Image | Kind::Video) && age >= 30 {
                shots.push(Candidate {
                    reason: format!("Taken {} ago", plural(age, "day")),
                    found: f,
                });
            }
    };
    walk_files(
        idx,
        &home_walk,
        cancel,
        |l| {
            if l.flags.is_dataless() || l.alloc == 0 {
                return false;
            }
            let age = days_ago(now, stamp_to_unix(l.mtime.max(l.added))).unwrap_or(0);
            (matches!(l.kind, Kind::Installer | Kind::Archive) && age >= 7)
                || (l.alloc >= 500 * MB && age >= 365)
                || (matches!(l.kind, Kind::Image | Kind::Video) && age >= 30 && shot_name(l.name))
        },
        &mut handle,
    );
    walk_files(
        idx,
        &downloads_walk,
        cancel,
        |l| !l.flags.is_dataless() && l.alloc > 0,
        &mut handle,
    );

    let mut caches = Vec::new();
    for (rel, why) in DEV_CACHES {
        if let Some(f) = found_at(idx, &r.home.join(rel)).filter(|f| f.alloc > 0) {
            caches.push(Candidate {
                found: f,
                reason: (*why).into(),
            });
        }
    }
    for (rel, why) in DEV_CACHE_PARENTS {
        for f in children(idx, &r.home.join(rel)) {
            if f.alloc > 0 {
                caches.push(Candidate {
                    found: f,
                    reason: (*why).into(),
                });
            }
        }
    }

    let targets = rust_targets(idx, r, cancel);
    let cats = vec![
        (Category::Installers, installers),
        (Category::DevCaches, caches),
        (Category::RustTargets, targets),
        (Category::LargeOld, large_old),
        (Category::OldDownloads, old_downloads),
        (Category::Screenshots, shots),
    ];
    (normalize(cats), apps)
}

/// Every child of `dir` (files and folders), with folder rollups. A changed folder in a
/// size-only area (~/Library) is listed from disk, since its base rows are stale.
fn children<C: Columns>(idx: &Index<C>, dir: &Path) -> Vec<Found> {
    if idx.size_only_changed().any(|(d, _)| d == dir) {
        let Ok(listing) = fs_core::read_dir_bulk(dir) else {
            return Vec::new();
        };
        return listing
            .into_iter()
            .filter(|e| !e.flags.contains(EntryFlags::SYMLINK))
            .map(|e| {
                let (size, alloc) = if e.flags.is_dir() {
                    idx.rollup(&e.path).unwrap_or((0, 0))
                } else {
                    (e.size, e.alloc_size)
                };
                Found {
                    name: e.name.clone(),
                    kind: e.kind,
                    flags: e.flags,
                    size,
                    alloc,
                    mtime: index::to_stamp(Some(e.modified)),
                    ctime: index::to_stamp(Some(e.created)),
                    added: index::to_stamp(e.added),
                    path: e.path,
                }
            })
            .collect();
    }
    let Some(id) = lookup(&idx.base, dir) else {
        return Vec::new();
    };
    let end = idx.base.subtree_end(id);
    let mut out = Vec::new();
    let mut c = id + 1;
    while c < end {
        if let Some(f) = found_at(idx, &path_of(&idx.base, c)) {
            out.push(f);
        }
        c = idx.base.subtree_end(c);
    }
    out
}

/// `target/` folders next to a `Cargo.toml` (outside ~/Library) where nothing has changed for
/// 30 days.
fn rust_targets<C: Columns>(idx: &Index<C>, r: &Rules, cancel: &AtomicBool) -> Vec<Candidate> {
    let base = &idx.base;
    let Some(home) = lookup(base, &r.home) else {
        return Vec::new();
    };
    let skip: HashSet<u32> = [r.home.join("Library"), r.home.join(".Trash")]
        .iter()
        .filter_map(|p| lookup(base, p))
        .collect();
    let mut out = Vec::new();
    let mut id = home + 1;
    let end = base.subtree_end(home);
    while id < end {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        let f = base.flags(id);
        if !f.is_dir() || f.contains(EntryFlags::SYMLINK) {
            id += 1;
            continue;
        }
        if skip.contains(&id) || f.is_package() {
            id = base.subtree_end(id);
            continue;
        }
        if base.name(id) == "target" {
            let p = path_of(base, id);
            let has_manifest = p
                .parent()
                .and_then(|d| lookup(base, &d.join("Cargo.toml")))
                .is_some();
            let newest = base
                .subtree(id)
                .map(|i| base.mtime(i))
                .max()
                .unwrap_or(0);
            let age = days_ago(r.now_unix, stamp_to_unix(newest)).unwrap_or(0);
            if has_manifest
                && age >= 30
                && let Some(found) = found_at(idx, &p).filter(|f| f.alloc > 0)
            {
                out.push(Candidate {
                    reason: format!("Nothing built for {}", plural(age, "day")),
                    found,
                });
            }
            id = base.subtree_end(id);
            continue;
        }
        id += 1;
    }
    out
}

/// Apps not opened for 6 months, leaving out Apple's own and apps Spotlight has no date for.
pub fn unused_apps(
    apps: Vec<Found>,
    now: i64,
    last_used: &dyn Fn(&Path) -> Option<i64>,
    bundle_id: &dyn Fn(&Path) -> Option<String>,
) -> Vec<Candidate> {
    apps.into_iter()
        .filter(|a| !bundle_id(&a.path).is_some_and(|b| b.starts_with("com.apple.")))
        .filter_map(|a| {
            let t = last_used(&a.path)?;
            let days = (now - t) / DAY;
            (days >= 180).then(|| Candidate {
                reason: format!("Last opened {} ago", plural(days / 30, "month")),
                found: a,
            })
        })
        .collect()
}

/// An app's bundle identifier, from its Info.plist.
pub fn bundle_id(app: &Path) -> Option<String> {
    let v = plist::Value::from_file(app.join("Contents/Info.plist")).ok()?;
    v.as_dictionary()?
        .get("CFBundleIdentifier")?
        .as_string()
        .map(String::from)
}

/// The extra copies of each duplicate set (the default kept copy isn't listed).
pub fn duplicate_candidates(groups: &[DupGroup], home: &Path) -> Vec<Candidate> {
    let mut out = Vec::new();
    for g in groups {
        let keep = default_keep(g);
        let kept = &g.files[keep].path;
        let shown = match kept.strip_prefix(home) {
            Ok(rel) => format!("~/{}", rel.display()),
            Err(_) => kept.display().to_string(),
        };
        for (i, f) in g.files.iter().enumerate() {
            if i != keep {
                out.push(Candidate {
                    found: f.clone(),
                    reason: format!("Same as {shown} (kept)"),
                });
            }
        }
    }
    out
}

/// Put categories in display order, merging repeats, and let each item belong to the first
/// category that claims it.
pub fn normalize(mut cats: Vec<(Category, Vec<Candidate>)>) -> Vec<(Category, Vec<Candidate>)> {
    cats.sort_by_key(|(c, _)| *c);
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut out: Vec<(Category, Vec<Candidate>)> = Vec::new();
    for (c, items) in cats {
        let items: Vec<Candidate> = items
            .into_iter()
            .filter(|i| seen.insert(i.found.path.clone()))
            .collect();
        match out.last_mut() {
            Some((k, v)) if *k == c => v.extend(items),
            _ => out.push((c, items)),
        }
    }
    out.retain(|(_, v)| !v.is_empty());
    out
}

/// Build the window's checklist. `bytes` gives each item's reclaimable size.
pub fn freeup_checklist(
    cats: Vec<(Category, Vec<Candidate>)>,
    bytes: impl Fn(&Found) -> u64,
) -> Checklist {
    let mut groups = Vec::new();
    for (c, cands) in normalize(cats) {
        let mut items: Vec<Item> = cands
            .into_iter()
            .map(|cand| {
                let f = cand.found;
                Item {
                    bytes: bytes(&f),
                    size: f.size,
                    mtime: f.mtime,
                    detail: cand.reason,
                    checked: c.default_on(),
                    kind: f.kind,
                    flags: f.flags,
                    name: f.name,
                    path: f.path,
                    dest: None,
                }
            })
            .collect();
        items.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
        groups.push(Group {
            title: c.title().into(),
            note: c.note().into(),
            items,
            ..Default::default()
        });
    }
    Checklist { groups }
}
